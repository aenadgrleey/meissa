use crate::clock::now_ms;
use anyhow::{Context, Result, bail, ensure};
pub use dialog_events::{DialogEvent as Event, Record, Segment};
use dialog_events::{Envelope, EventId, Kind, MachineId, Recipients, Retention};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    fs::File,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

/// A journal write and the local data that must commit with it.
pub(crate) struct Entry {
    pub event: Event,
    pub recipients: Recipients,
    pub caused_by: Option<EventId>,
    pub checkpoint: Option<String>,
    pub summary: Option<String>,
}

impl From<Event> for Entry {
    fn from(event: Event) -> Self {
        Self {
            event,
            recipients: Recipients::InScope,
            caused_by: None,
            checkpoint: None,
            summary: None,
        }
    }
}

impl Entry {
    pub fn caused_by(mut self, id: EventId) -> Self {
        self.caused_by = Some(id);
        self
    }
}

#[derive(Clone)]
pub struct DialogStore {
    pub(crate) exec: crate::exec::Registry,
    db: Arc<Mutex<Connection>>,
    changes: watch::Sender<i64>,
    owner: Arc<tokio::sync::Mutex<()>>,
    machine_id: MachineId,
    live: broadcast::Sender<Envelope>,
}

impl DialogStore {
    pub fn open(path: &Path) -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;

        let mut db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        db.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;")
            .context("Cannot acquire exclusive access to the Machine database")?;
        let machine_id = crate::schema::init(&mut db)?;
        let last = db.query_row("SELECT coalesce(max(seq),0) FROM events", [], |r| r.get(0))?;
        Ok(Self {
            db: Arc::new(Mutex::new(db)),
            changes: watch::channel(last).0,
            exec: Default::default(),
            owner: Default::default(),
            machine_id,
            live: broadcast::channel(512).0,
        })
    }
    pub(crate) fn claim_dispatch(&self) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        self.owner
            .clone()
            .try_lock_owned()
            .context("A dialog orchestrator is already running")
    }
    pub(crate) fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().expect("database lock poisoned")
    }
    pub fn subscribe(&self) -> watch::Receiver<i64> {
        self.changes.subscribe()
    }
    pub fn machine_id(&self) -> MachineId {
        self.machine_id
    }

    /// Trusted local observers only. Remote delivery must check the recipient.
    /// Late subscribers never receive previous updates.
    pub fn live(&self) -> broadcast::Receiver<Envelope> {
        self.live.subscribe()
    }

    pub(crate) fn emit_live(&self, dialog: Uuid, caused_by: EventId, event: Event) -> Result<()> {
        ensure!(
            event.retention() == Retention::Ephemeral,
            "Durable events require the journal"
        );
        let envelope = Envelope {
            id: Uuid::new_v4(),
            dialog,
            owner_machine: self.machine_id,
            recipients: Recipients::InScope,
            created_at: now_ms()?,
            caused_by: Some(caused_by),
            event,
        };
        // A missing subscriber is expected when every Remote is offline.
        let _ = self.live.send(envelope);
        Ok(())
    }

    /// Reject a delayed headless cancellation once its specific answer has ended.
    pub fn cancel_answer(&self, dialog: Uuid, start: EventId) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM events AS s
             WHERE s.dialog=?1 AND s.event_id=?2 AND json_type(s.payload,'$.AnswerStarted')='object'
             AND NOT EXISTS (SELECT 1 FROM events AS e WHERE e.dialog=s.dialog AND e.seq>s.seq
                AND (json_type(e.payload,'$.Answer') IS NOT NULL OR e.payload=json_quote('Cancelled')
                 OR json_type(e.payload,'$.ProviderFailed') IS NOT NULL
                 OR json_type(e.payload,'$.DeliveryUncertain') IS NOT NULL)))",
            params![dialog.to_string(), start.to_string()],
            |row| row.get(0),
        )?;
        ensure!(active, "Answer is no longer active");
        let (seq, _) = self.insert(&tx, dialog, Event::Cancel.into())?;
        tx.commit()?;
        self.changes.send_replace(seq);
        Ok(())
    }

    /// Only client commands enter through this API. The orchestrator owns results.
    pub fn append(&self, dialog: Uuid, event: Event) -> Result<i64> {
        self.append_with_context(dialog, event, &[])
    }

    /// Seed the first segment without introducing executable Message commands.
    pub fn create_with_context(
        &self,
        dialog: Uuid,
        segment: Segment,
        turns: &[(String, String)],
    ) -> Result<()> {
        let provider = crate::AgentRegistry::open(self.clone())
            .get(&segment.agent)?
            .provider;
        ensure!(
            !matches!(
                crate::ProviderRegistry::open(self.clone()).get(&provider)?,
                crate::ProviderConfig::Claude { .. }
            ),
            "Claude Code does not support imported history"
        );
        self.append_with_context(dialog, Event::Created(segment), turns)?;
        Ok(())
    }

    pub(crate) fn initial_context(&self, dialog: Uuid) -> Result<Vec<(String, String)>> {
        let json: Option<String> = self
            .db()
            .prepare_cached("SELECT turns FROM initial_context WHERE dialog=?")?
            .query_row([dialog.to_string()], |r| r.get(0))
            .optional()?;
        Ok(match json {
            Some(text) => serde_json::from_str(&text)?,
            None => vec![],
        })
    }

    fn append_with_context(
        &self,
        dialog: Uuid,
        event: Event,
        turns: &[(String, String)],
    ) -> Result<i64> {
        let mut db = self.db();
        let tx = db.transaction()?;
        ensure!(
            event.kind() == Kind::Command,
            "Only commands can be appended by clients"
        );
        if let Event::ResumeProvider(name) = &event {
            ensure!(dialog.is_nil(), "Provider resume must be global");
            ensure!(
                tx.prepare_cached("SELECT 1 FROM providers WHERE id=?")?
                    .exists([name])?,
                "Unknown provider"
            );
        } else {
            ensure!(!dialog.is_nil(), "Missing dialog ID");
            let exists = tx
                .prepare_cached("SELECT 1 FROM events WHERE dialog=?")?
                .exists([dialog.to_string()])?;
            if matches!(event, Event::Created(_)) {
                ensure!(!exists, "Dialog already exists");
            } else {
                ensure!(exists, "Unknown dialog");
            }
            match &event {
                Event::Created(segment) | Event::Switch(segment) => {
                    ensure!(!segment.id.is_nil(), "Missing segment ID");
                    ensure!(
                        tx.prepare_cached("SELECT 1 FROM agents WHERE id=?")?
                            .exists([&segment.agent])?,
                        "Unknown agent"
                    );
                }
                Event::Message(id, text) => {
                    ensure!(!id.is_nil() && !text.trim().is_empty(), "Invalid message")
                }
                Event::Retry | Event::Cancel => {}
                _ => bail!("Only the orchestrator may publish results"),
            }
        }
        if !turns.is_empty() {
            tx.execute(
                "INSERT INTO initial_context VALUES (?,?)",
                params![dialog.to_string(), serde_json::to_string(turns)?],
            )?;
        }
        let (seq, _) = self.insert(&tx, dialog, event.into())?;
        tx.commit()?;
        self.changes.send_replace(seq);
        Ok(seq)
    }

    pub(crate) fn commit(&self, dialog: Uuid, entry: Entry) -> Result<(i64, EventId)> {
        self.commit_all(dialog, [entry])
    }

    /// Publish a task result and any cancellation feedback together.
    pub(crate) fn commit_all(
        &self,
        dialog: Uuid,
        entries: impl IntoIterator<Item = Entry>,
    ) -> Result<(i64, EventId)> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let mut last = None;
        for entry in entries {
            ensure!(
                entry.event.kind() != Kind::Command,
                "Use append for commands"
            );
            last = Some(self.insert(&tx, dialog, entry)?);
        }
        let last = last.context("Empty commit")?;
        tx.commit()?;
        self.changes.send_replace(last.0);
        Ok(last)
    }

    fn insert(
        &self,
        tx: &rusqlite::Transaction<'_>,
        dialog: Uuid,
        entry: Entry,
    ) -> Result<(i64, EventId)> {
        let Entry {
            event,
            recipients,
            caused_by,
            checkpoint,
            summary,
        } = entry;
        ensure!(
            event.retention() == Retention::Durable,
            "Ephemeral events cannot enter the journal"
        );
        ensure!(
            recipients.valid_for(self.machine_id, &event),
            "Recipients outside event scope"
        );
        let targets = match &recipients {
            Recipients::InScope => None,
            Recipients::Only(_) => Some(serde_json::to_string(&recipients)?),
        };
        ensure!(
            matches!(event, Event::SummaryFinished { .. }) == summary.is_some(),
            "Summary must commit with its text"
        );
        let feedback = event.kind() == Kind::Feedback;
        ensure!(
            !feedback || caused_by.is_some(),
            "Feedback requires a command"
        );
        if let Some(parent) = caused_by {
            // Facts can refer to very large messages. Only feedback needs the parent payload.
            let payload: Option<String> = tx
                .prepare_cached(
                    "SELECT CASE WHEN ? THEN payload END FROM events WHERE dialog=? AND event_id=?",
                )?
                .query_row(
                    params![feedback, dialog.to_string(), parent.to_string()],
                    |r| r.get(0),
                )
                .context("Unknown cause in this dialog")?;
            if let Some(payload) = payload {
                ensure!(
                    serde_json::from_str::<Event>(&payload)?.kind() == Kind::Command,
                    "Feedback must reference a command"
                );
            }
        }
        let id = Uuid::new_v4();
        let created_at = now_ms()?;
        tx.execute(
            "INSERT INTO events(dialog,payload,event_id,created_at,caused_by,recipients) VALUES(?,?,?,?,?,?)",
            params![
                dialog.to_string(),
                serde_json::to_string(&event)?,
                id.to_string(),
                created_at,
                caused_by.map(|id| id.to_string()), targets
            ],
        )?;
        let seq = tx.last_insert_rowid();
        if let Some(text) = summary {
            tx.execute(
                "INSERT INTO dialog_summaries(event_id,text) VALUES(?,?)",
                params![id.to_string(), text],
            )?;
        }
        if let Some(data) = checkpoint {
            tx.execute(
                "INSERT INTO driver_checkpoints(seq,payload) VALUES(?,?)",
                params![seq, data],
            )?;
        }
        Ok((seq, id))
    }

    pub(crate) fn summary(&self, id: EventId) -> Result<String> {
        Ok(self.db().query_row(
            "SELECT text FROM dialog_summaries WHERE event_id=?",
            [id.to_string()],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn checkpoint(&self, dialog: Uuid, seq: i64) -> Result<String> {
        // Older databases embedded driver fields in the event itself. Never rewrite the log.
        Ok(self.db().query_row(
            "SELECT coalesce(c.payload, json_extract(e.payload,'$.Dispatched'),
                json_extract(e.payload,'$.Answer')) FROM events e
             LEFT JOIN driver_checkpoints c ON c.seq=e.seq WHERE e.dialog=? AND e.seq=?",
            params![dialog.to_string(), seq],
            |row| row.get(0),
        )?)
    }
    pub fn since(&self, after: i64) -> Result<Vec<Record>> {
        self.page(after, i64::MAX, -1)
    }

    pub fn has_dialog(&self, id: Uuid) -> Result<bool> {
        Ok(!id.is_nil()
            && self
                .db()
                .prepare_cached("SELECT 1 FROM events WHERE dialog=?")?
                .exists([id.to_string()])?)
    }

    /// Read one dialog in journal order using the (dialog, seq) index.
    pub fn dialog_page(
        &self,
        id: Uuid,
        after: i64,
        through: i64,
        limit: u32,
    ) -> Result<Vec<Record>> {
        let db = self.db();
        let mut q = db.prepare_cached(
            "SELECT seq,dialog,payload,event_id,created_at,caused_by,recipients FROM events
             WHERE dialog=? AND seq>? AND seq<=? ORDER BY seq LIMIT ?",
        )?;
        self.records(q.query(params![id.to_string(), after, through, limit])?)
    }

    pub fn page(&self, after: i64, through: i64, limit: i64) -> Result<Vec<Record>> {
        let db = self.db();
        let mut q = db.prepare_cached(
            "SELECT seq,dialog,payload,event_id,created_at,caused_by,recipients FROM events WHERE seq>? AND seq<=? ORDER BY seq LIMIT ?",
        )?;
        self.records(q.query([after, through, limit])?)
    }

    fn records(&self, mut rows: rusqlite::Rows<'_>) -> Result<Vec<Record>> {
        let mut records = vec![];
        while let Some(row) = rows.next()? {
            let event: Event = serde_json::from_str(row.get_ref(2)?.as_str()?)?;
            ensure!(
                event.retention() == Retention::Durable,
                "Ephemeral event in journal"
            );
            let recipients: Recipients = row
                .get::<_, Option<String>>(6)?
                .map(|s| serde_json::from_str(&s))
                .transpose()?
                .unwrap_or_default();
            ensure!(
                recipients.valid_for(self.machine_id, &event),
                "Invalid journal recipients"
            );
            records.push(Record {
                seq: row.get(0)?,
                envelope: Envelope {
                    owner_machine: self.machine_id,
                    recipients,
                    id: row.get::<_, String>(3)?.parse()?,
                    created_at: row.get(4)?,
                    caused_by: row
                        .get::<_, Option<String>>(5)?
                        .map(|s| s.parse())
                        .transpose()?,
                    dialog: row.get::<_, String>(1)?.parse()?,
                    event,
                },
            });
        }
        Ok(records)
    }
}

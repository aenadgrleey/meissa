//! The durable journal and private data tied to its records.
//! Only MachineStore can insert a record, inside its open transaction.
use crate::{DialogId, Event, Record, clock::now_ms};
use anyhow::{Context, Result, ensure};
use dialog_events::{Envelope, EventId, Kind, MachineId, Recipients, Retention};
use dialog_segment::Message;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::sync::{Arc, Mutex, MutexGuard};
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
pub struct EventStore {
    db: Arc<Mutex<Connection>>,
    machine_id: MachineId,
}

impl EventStore {
    pub(super) fn new(db: Connection, machine_id: MachineId) -> Self {
        Self {
            db: Arc::new(Mutex::new(db)),
            machine_id,
        }
    }

    pub(super) fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().expect("database lock poisoned")
    }

    pub(super) fn last_seq(&self) -> Result<i64> {
        Ok(self
            .db()
            .query_row("SELECT coalesce(max(seq),0) FROM events", [], |r| r.get(0))?)
    }

    pub(super) fn machine_id(&self) -> MachineId {
        self.machine_id
    }

    pub(super) fn answer_active(
        tx: &Transaction<'_>,
        dialog: Uuid,
        start: EventId,
    ) -> Result<bool> {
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
        Ok(active)
    }

    pub(super) fn seed(
        tx: &Transaction<'_>,
        dialog: Uuid,
        turns: &[(String, String)],
    ) -> Result<()> {
        if !turns.is_empty() {
            tx.execute(
                "INSERT INTO initial_context VALUES (?,?)",
                params![dialog.to_string(), serde_json::to_string(turns)?],
            )?;
        }
        Ok(())
    }

    pub(super) fn initial_context(&self, dialog: Uuid) -> Result<Vec<(String, String)>> {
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

    pub(super) fn insert(
        &self,
        tx: &Transaction<'_>,
        dialog: Uuid,
        entry: Entry,
    ) -> Result<Record> {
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
        Ok(Record {
            seq,
            envelope: Envelope {
                id,
                dialog,
                owner_machine: self.machine_id,
                recipients,
                created_at,
                caused_by,
                event,
            },
        })
    }

    pub(crate) fn messages(&self, id: DialogId, inputs: &[i64]) -> Result<Vec<Message>> {
        let db = self.db();
        let dialog = id.to_string();
        let mut q = db.prepare_cached("SELECT payload FROM events WHERE dialog=? AND seq=?")?;
        inputs
            .iter()
            .map(|seq| {
                let data: String = q.query_row(params![dialog, seq], |r| r.get(0))?;
                let Event::Message(id, text) = serde_json::from_str(&data)? else {
                    anyhow::bail!("Expected a queued message")
                };
                Ok(Message { id, text })
            })
            .collect()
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
        self.page_in(&self.db(), after, through, limit)
    }

    pub(super) fn page_in(
        &self,
        db: &Connection,
        after: i64,
        through: i64,
        limit: i64,
    ) -> Result<Vec<Record>> {
        let mut q = db.prepare_cached(
            "SELECT seq,dialog,payload,event_id,created_at,caused_by,recipients FROM events WHERE seq>? AND seq<=? ORDER BY seq LIMIT ?",
        )?;
        self.records(q.query([after, through, limit])?)
    }

    pub(super) fn records(&self, mut rows: rusqlite::Rows<'_>) -> Result<Vec<Record>> {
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

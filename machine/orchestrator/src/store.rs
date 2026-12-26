//! The single write boundary for the Machine journal and its projections.
mod events;
pub(crate) mod profiles;
mod projections;
mod reducer;
mod rows;
mod schema;

pub(crate) use events::Entry;
pub use events::EventStore;
pub use projections::ProjectionStore;
pub(crate) use projections::Snapshot;
pub use rows::RowReader;

use crate::clock::now_ms;
use anyhow::{Context, Result, bail, ensure};
pub use dialog_events::{DialogEvent as Event, Record, Segment};
use dialog_events::{Envelope, EventId, Kind, MachineId, Recipients, Retention};
use rusqlite::{Connection, Transaction};
use std::{
    collections::HashMap,
    fs::File,
    path::Path,
    sync::{Arc, MutexGuard},
};
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

#[derive(Clone)]
pub struct MachineStore {
    pub(crate) auth: crate::auth::Requests,
    pub(crate) exec: crate::exec::Registry,
    journal: EventStore,
    projections: ProjectionStore,
    changes: watch::Sender<i64>,
    directory: watch::Sender<()>,
    owner: Arc<tokio::sync::Mutex<()>>,
    live: broadcast::Sender<Envelope>,
    drafts: watch::Sender<Drafts>,
}

/// Answers that are being written, by dialog: the attempt and the text so far.
pub type Drafts = HashMap<Uuid, (EventId, String)>;

impl MachineStore {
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
        let journal = EventStore::new(db, machine_id);
        let last = EventStore::last_seq(&journal.db())?;
        let projections = ProjectionStore::open(journal.clone())?;
        Ok(Self {
            auth: Default::default(),
            journal,
            projections,
            changes: watch::channel(last).0,
            directory: watch::channel(()).0,
            exec: Default::default(),
            owner: Default::default(),
            live: broadcast::channel(512).0,
            drafts: Default::default(),
        })
    }

    /// Read committed records. Writes always go through the Machine transaction.
    pub fn journal(&self) -> &EventStore {
        &self.journal
    }

    /// Read the derived state on the same connection as the journal.
    pub fn projections(&self) -> &ProjectionStore {
        &self.projections
    }

    pub(crate) fn claim_dispatch(&self) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        self.owner
            .clone()
            .try_lock_owned()
            .context("A Machine orchestrator is already running")
    }
    pub(crate) fn db(&self) -> MutexGuard<'_, Connection> {
        self.journal.db()
    }
    pub fn directory_changes(&self) -> watch::Receiver<()> {
        self.directory.subscribe()
    }
    pub(crate) fn directory_changed(&self) {
        self.directory.send_replace(());
    }
    pub fn subscribe(&self) -> watch::Receiver<i64> {
        self.changes.subscribe()
    }
    pub fn machine_id(&self) -> MachineId {
        self.journal.machine_id()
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
        if let Event::AnswerDelta { text } = &event {
            self.drafts.send_modify(|drafts| {
                let draft = drafts
                    .entry(dialog)
                    .or_insert_with(|| (caused_by, String::new()));
                if draft.0 != caused_by {
                    *draft = (caused_by, String::new());
                }
                draft.1.push_str(text);
            });
        }
        let envelope = Envelope {
            id: Uuid::new_v4(),
            dialog,
            owner_machine: self.machine_id(),
            recipients: Recipients::InScope,
            created_at: now_ms()?,
            caused_by: Some(caused_by),
            event,
        };
        // A missing subscriber is expected when every Remote is offline.
        let _ = self.live.send(envelope);
        Ok(())
    }

    /// A reader that falls behind sees the latest text, not every piece.
    pub fn drafts(&self) -> watch::Receiver<Drafts> {
        self.drafts.subscribe()
    }

    /// The result is in the tables, so the unfinished text has no use.
    pub(crate) fn drop_draft(&self, dialog: Uuid) {
        self.drafts
            .send_if_modified(|drafts| drafts.remove(&dialog).is_some());
    }

    /// Reject a delayed headless cancellation once its specific answer has ended.
    pub fn cancel_answer(&self, dialog: Uuid, start: EventId) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        ensure!(
            ProjectionStore::answer_active(&tx, dialog, start)?,
            "Answer is no longer active"
        );
        let (seq, _) = self.insert(&tx, dialog, Event::Cancel.into())?;
        self.publish(tx, seq)
    }

    /// A concurrent failure may have extended the pause after the clock tick.
    pub(super) fn resume_if_due(&self, provider: String, deadline: i64) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        if !ProjectionStore::deadline_matches(&tx, &provider, deadline)? {
            return Ok(());
        }
        let (seq, _) = self.insert(&tx, Uuid::nil(), Event::ResumeProvider(provider).into())?;
        self.publish(tx, seq)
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
            .auth_profile_id;
        ensure!(
            !matches!(
                crate::ProviderRegistry::open(self.clone()).by_id(&provider)?,
                crate::ProviderConfig::Claude { .. }
            ),
            "Claude Code does not support imported history"
        );
        self.append_with_context(dialog, Event::Created(segment), turns)?;
        Ok(())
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
        let mut event = event;
        if let Event::ResumeProvider(name) = &mut event {
            ensure!(dialog.is_nil(), "Provider resume must be global");
            *name = profiles::resolve(&tx, name)?;
        } else {
            ensure!(!dialog.is_nil(), "Missing dialog ID");
            let exists = ProjectionStore::contains(&tx, dialog)?;
            if matches!(event, Event::Created(_)) {
                ensure!(!exists, "Dialog already exists");
            } else {
                ensure!(exists, "Unknown dialog");
            }
            match &event {
                Event::Created(segment) | Event::Switch(segment) => {
                    ensure!(!segment.id.is_nil(), "Missing segment ID");
                    ensure!(
                        tx.execute("INSERT INTO segment_bindings(dialog,segment,agent,profile_id,instructions,model) SELECT ?,?,id,provider,instructions,model FROM agents WHERE id=?",
                            rusqlite::params![dialog.to_string(),segment.id.to_string(),segment.agent])?==1,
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
        if let Event::Created(segment) = &event {
            EventStore::seed(&tx, segment.id, turns)?;
        }
        let queued_while_stopped =
            matches!(event, Event::Message(..)) && ProjectionStore::send_blocked(&tx, dialog)?;
        let (mut seq, cause) = self.insert(&tx, dialog, event.into())?;
        if queued_while_stopped {
            seq = self
                .insert(
                    &tx,
                    dialog,
                    Entry::from(Event::SendStopped).caused_by(cause),
                )?
                .0;
        }
        self.publish(tx, seq)?;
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
        self.publish(tx, last.0)?;
        Ok(last)
    }

    fn insert(&self, tx: &Transaction<'_>, dialog: Uuid, entry: Entry) -> Result<(i64, EventId)> {
        let record = self.journal.insert(tx, dialog, entry)?;
        let position = (record.seq, record.envelope.id);
        reducer::reduce(tx, &record)?;
        Ok(position)
    }

    fn publish(&self, tx: Transaction<'_>, last_seq: i64) -> Result<()> {
        // Keep the connection lock through notification so later commits cannot overtake it.
        tx.commit()?;
        self.changes.send_replace(last_seq);
        Ok(())
    }
}

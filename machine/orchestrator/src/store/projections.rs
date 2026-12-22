//! Durable Machine state. The journal owns the payloads. Queue and history
//! rows point to immutable events, including the exact inputs of each answer.
use super::EventStore;
use crate::{
    DialogId, Event, Record, policy,
    projection::{Pending, Projection, QueueChange},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

// Bump when the reducer or the serialized state changes. Rebuild only derived data.
const VERSION: i64 = 2;
const SCHEMA: &str = "
    CREATE TABLE projection_progress (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1), version INTEGER NOT NULL, seq INTEGER NOT NULL);
    CREATE TABLE auth_profiles (
        id TEXT PRIMARY KEY, state TEXT NOT NULL, revision INTEGER NOT NULL);
    CREATE TABLE profile_names (name TEXT PRIMARY KEY, profile_id TEXT NOT NULL);
    CREATE INDEX profile_aliases ON profile_names(profile_id);
    CREATE TABLE dialog_states (
        dialog TEXT PRIMARY KEY, created_seq INTEGER NOT NULL, updated_seq INTEGER NOT NULL,
        has_work INTEGER NOT NULL, state TEXT NOT NULL);
    CREATE UNIQUE INDEX dialog_creation ON dialog_states(created_seq);
    CREATE INDEX dialog_changes ON dialog_states(updated_seq,dialog);
    CREATE INDEX dialog_work ON dialog_states(created_seq) WHERE has_work=1;
    CREATE TABLE pending_commands (
        dialog TEXT NOT NULL, seq INTEGER NOT NULL REFERENCES events(seq), command TEXT NOT NULL,
        PRIMARY KEY(dialog,seq)) WITHOUT ROWID;
    CREATE TABLE dialog_history (
        dialog TEXT NOT NULL, answer INTEGER NOT NULL, seq INTEGER NOT NULL REFERENCES events(seq),
        PRIMARY KEY(dialog,answer,seq)) WITHOUT ROWID;
    CREATE TABLE pause_sources (
        seq INTEGER PRIMARY KEY REFERENCES events(seq), provider TEXT NOT NULL);
    CREATE INDEX pause_source_provider ON pause_sources(provider);
    CREATE TABLE provider_pauses (
        provider TEXT PRIMARY KEY, error TEXT NOT NULL, retry_at INTEGER);
";

#[derive(Clone)]
pub struct ProjectionStore {
    // Reads and rebuilds share the exact same SQLite connection as journal writes.
    pub(super) journal: EventStore,
}

impl ProjectionStore {
    pub(super) fn open(journal: EventStore, last: i64) -> Result<Self> {
        let store = Self { journal };
        store.prepare(last)?;
        Ok(store)
    }

    pub fn has_dialog(&self, id: DialogId) -> Result<bool> {
        Self::contains(&self.journal.db(), id)
    }

    pub(super) fn contains(db: &Connection, id: DialogId) -> Result<bool> {
        Ok(!id.is_nil()
            && db
                .prepare_cached("SELECT 1 FROM dialog_states WHERE dialog=?")?
                .exists([id.to_string()])?)
    }

    pub(super) fn deadline_matches(
        tx: &Transaction<'_>,
        provider: &str,
        deadline: i64,
    ) -> Result<bool> {
        Ok(tx
            .prepare_cached("SELECT 1 FROM provider_pauses WHERE provider=? AND retry_at=?")?
            .exists(params![provider, deadline])?)
    }

    fn prepare(&self, last: i64) -> Result<()> {
        let mut db = self.journal.db();
        let count: i64 = db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN
                ('projection_progress','dialog_states','pending_commands','dialog_history','provider_pauses','pause_sources','auth_profiles','profile_names')",
            [], |r| r.get(0))?;
        let progress = if count == 8 {
            db.query_row(
                "SELECT version,seq FROM projection_progress WHERE singleton=1",
                [],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?
        } else {
            None
        };
        let mut through = match progress {
            Some((VERSION, seq)) if (0..=last).contains(&seq) => seq,
            _ => {
                let tx = db.transaction()?;
                tx.execute_batch(
                    "
                    DROP TABLE IF EXISTS profile_names;
                    DROP TABLE IF EXISTS auth_profiles;
                    DROP TABLE IF EXISTS pending_commands;
                    DROP TABLE IF EXISTS dialog_history;
                    DROP TABLE IF EXISTS dialog_states;
                    DROP TABLE IF EXISTS provider_pauses;
                    DROP TABLE IF EXISTS pause_sources;
                    DROP TABLE IF EXISTS projection_progress;",
                )?;
                tx.execute_batch(SCHEMA)?;
                tx.execute("INSERT INTO projection_progress VALUES(1,?,0)", [VERSION])?;
                tx.commit()?;
                0
            }
        };
        // No dispatch or publication until every page is committed. A crash
        // rolls back only the current page, including its progress marker.
        while through < last {
            let tx = db.transaction()?;
            let page = self.journal.page_in(&tx, through, last, 256)?;
            ensure!(
                !page.is_empty(),
                "Missing journal records during projection rebuild"
            );
            for record in page {
                through = record.seq;
                self.apply(&tx, record)
                    .with_context(|| format!("Projecting event {through}"))?;
            }
            tx.commit()?;
        }
        Ok(())
    }

    pub(super) fn apply(&self, tx: &Transaction<'_>, record: Record) -> Result<()> {
        let seq = record.seq;
        super::profiles::apply(tx, &record)?;
        let affected = match &record.envelope.event {
            Event::AuthProfile(f) => Some(f.profile_id()),
            Event::ProviderFailed {
                provider,
                error:
                    crate::ProviderError::UsageLimitReached { .. }
                    | crate::ProviderError::AuthenticationRequired,
                ..
            } => Some(provider.as_str()),
            _ => None,
        };
        if let Some(id) = affected
            && super::profiles::read(tx, id)?
                .as_ref()
                .is_none_or(super::profiles::stopped)
        {
            // Only latch unsent input. The selected prefix still owns its reply.
            tx.execute(
                "UPDATE dialog_states SET updated_seq=?,
                state=json_set(state,'$.stop_pending',json('true'))
                WHERE has_work=1 AND (dialog,json_extract(state,'$.segment.id')) IN
                (SELECT dialog,segment FROM segment_bindings WHERE profile_id=?)
                AND EXISTS (SELECT 1 FROM pending_commands q WHERE q.dialog=dialog_states.dialog
                    AND q.seq>coalesce(json_extract(state,'$.flight.batch.inputs[#-1]'),0))",
                params![seq, id],
            )?;
        }
        match &record.envelope.event {
            Event::AuthProfile(_) => {}
            Event::ResumeProvider(provider) => {
                tx.execute("DELETE FROM provider_pauses WHERE provider=?", [provider])?;
                // A Remote may see a different subset of failures. Retain the
                // individual sources until a resume visible to everyone.
                if record.envelope.recipients == crate::Recipients::InScope {
                    tx.execute("DELETE FROM pause_sources WHERE provider=?", [provider])?;
                } else {
                    tx.execute(
                        "INSERT INTO pause_sources VALUES(?,?)",
                        params![seq, provider],
                    )?;
                }
                tx.execute(
                    "UPDATE dialog_states SET updated_seq=? WHERE has_work=1
                     AND (dialog,json_extract(state,'$.segment.id')) IN (SELECT dialog,segment FROM segment_bindings WHERE profile_id=?)",
                    params![seq,provider],
                )?;
            }
            Event::AgentConfigurationChanged { .. } => {}
            event => {
                if let Event::ProviderFailed {
                    provider,
                    error,
                    retry_at,
                } = event
                    && policy::shared(error)
                {
                    tx.execute(
                        "INSERT INTO pause_sources VALUES(?,?)",
                        params![seq, provider],
                    )?;
                    let old = tx
                        .query_row(
                            "SELECT retry_at FROM provider_pauses WHERE provider=?",
                            [provider],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if old.is_none_or(|deadline| policy::extends_pause(deadline, *retry_at)) {
                        tx.execute(
                            "INSERT OR REPLACE INTO provider_pauses VALUES(?,?,?)",
                            params![provider, serde_json::to_string(error)?, retry_at],
                        )?;
                    }
                }
                self.project_dialog(tx, record)?;
            }
        }
        tx.prepare_cached("UPDATE projection_progress SET seq=? WHERE singleton=1")?
            .execute([seq])?;
        Ok(())
    }

    fn project_dialog(&self, tx: &Transaction<'_>, record: Record) -> Result<()> {
        let dialog = record.envelope.dialog.to_string();
        let seq = record.seq;
        let mut p = if matches!(record.envelope.event, Event::Created(_)) {
            Projection::default()
        } else {
            read_state(tx, &dialog)?
        };
        // Appending to a long queue never reads its older messages.
        let prefix = match &record.envelope.event {
            Event::AnswerStarted { messages, .. } => messages.len(),
            Event::LegacyStart { inputs, .. } => inputs.len(),
            Event::SummaryStarted { .. } | Event::SummaryFinished { .. } | Event::Switched => 1,
            Event::Answer { .. } | Event::Cancelled | Event::Failed(_) => {
                p.flight.as_ref().map_or(0, |f| f.batch.inputs.len())
            }
            _ => 0,
        };
        if prefix > 0 {
            self.load_queue(tx, &dialog, &mut p, prefix as i64)?;
            ensure!(p.pending.len() == prefix, "Incomplete queue prefix");
        }
        let incoming = matches!(record.envelope.event, Event::Message(..) | Event::Switch(_));
        match p.apply(record)? {
            QueueChange::None => {}
            QueueChange::Append => {
                let pending = p.pending.back().context("Missing queued command")?;
                tx.prepare_cached("INSERT INTO pending_commands VALUES(?,?,?)")?
                    .execute(params![
                        dialog,
                        seq,
                        serde_json::to_string(&pending.command)?
                    ])?;
            }
            QueueChange::Switch(input) => {
                remove_input(tx, &dialog, input)?;
                tx.execute("DELETE FROM dialog_history WHERE dialog=?", [&dialog])?;
            }
            QueueChange::Answer(inputs) => {
                let mut insert = tx.prepare_cached("INSERT INTO dialog_history VALUES(?,?,?)")?;
                for input in inputs {
                    remove_input(tx, &dialog, input)?;
                    insert.execute(params![dialog, seq, input])?;
                }
                insert.execute(params![dialog, seq, seq])?;
            }
            QueueChange::Discard(inputs) => {
                for input in inputs {
                    remove_input(tx, &dialog, input)?;
                }
            }
        }
        if incoming
            && !p.blocked
            && let Some(segment) = &p.segment
        {
            let binding: Option<String> = tx
                .prepare_cached(
                    "SELECT profile_id FROM segment_bindings WHERE dialog=? AND segment=?",
                )?
                .query_row(params![dialog, segment.id.to_string()], |r| r.get(0))
                .optional()?;
            if let Some(id) = binding
                && let Some(s) = super::profiles::read(tx, &id)?
            {
                p.stop_pending |= super::profiles::stopped(&s);
            }
        }
        let work = p.flight.is_some()
            || p.accepted_cancel.is_some()
            || !p.pending_cancels.is_empty()
            || tx
                .prepare_cached("SELECT 1 FROM pending_commands WHERE dialog=?")?
                .exists([&dialog])?;
        tx.prepare_cached(
            "INSERT INTO dialog_states VALUES(?1,?2,?2,?3,?4) ON CONFLICT(dialog) DO UPDATE SET
             updated_seq=excluded.updated_seq, has_work=excluded.has_work, state=excluded.state",
        )?
        .execute(params![dialog, seq, work, serde_json::to_string(&p)?])?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn dialog(&self, id: DialogId) -> Result<Projection> {
        self.projected_dialog(&self.journal.db(), id)
    }

    pub(super) fn projected_dialog(&self, db: &Connection, id: DialogId) -> Result<Projection> {
        let dialog = id.to_string();
        let mut p = read_state(db, &dialog)?;
        self.load_queue(db, &dialog, &mut p, -1)?;
        Ok(p)
    }

    fn load_queue(
        &self,
        db: &Connection,
        dialog: &str,
        p: &mut Projection,
        limit: i64,
    ) -> Result<()> {
        let mut q = db.prepare_cached(
            "SELECT q.seq,e.event_id,q.command
             FROM pending_commands q JOIN events e ON e.seq=q.seq
             WHERE q.dialog=? ORDER BY q.seq LIMIT ?",
        )?;
        let mut rows = q.query(params![dialog, limit])?;
        while let Some(row) = rows.next()? {
            p.pending.push_back(Pending {
                seq: row.get(0)?,
                id: row.get_ref(1)?.as_str()?.parse()?,
                command: serde_json::from_str(row.get_ref(2)?.as_str()?)?,
            });
        }
        Ok(())
    }

    /// Directory entries still pass through the same recipient checks as journal delivery.
    pub fn directory_entries(&self, recipient: crate::Recipient) -> Result<Vec<(DialogId, Event)>> {
        let db = self.journal.db();
        let mut q = db.prepare_cached(
            "SELECT e.seq,e.dialog,e.payload,e.event_id,e.created_at,e.caused_by,e.recipients
             FROM (SELECT created_seq AS seq FROM dialog_states UNION ALL SELECT seq FROM pause_sources) d
             JOIN events e ON e.seq=d.seq ORDER BY d.seq")?;
        Ok(self
            .journal
            .records(q.query([])?)?
            .into_iter()
            .filter_map(|r| {
                let e = r.envelope;
                e.for_publication(recipient)?;
                Some((e.dialog, e.event))
            })
            .collect())
    }

    pub(crate) fn history(
        &self,
        id: DialogId,
        p: &Projection,
    ) -> Result<Vec<(Vec<String>, String)>> {
        let mut turns = Vec::new();
        if !p.switched {
            turns.extend(
                self.journal
                    .initial_context(id)?
                    .into_iter()
                    .map(|(u, a)| (vec![u], a)),
            );
        }
        let db = self.journal.db();
        let mut q = db.prepare_cached(
            "SELECT e.payload FROM dialog_history h JOIN events e ON e.seq=h.seq
             WHERE h.dialog=? AND h.answer<=? ORDER BY h.answer,h.seq",
        )?;
        let mut rows = q.query(params![id.to_string(), p.last_answer])?;
        let mut messages = Vec::new();
        while let Some(row) = rows.next()? {
            match serde_json::from_str(row.get_ref(0)?.as_str()?)? {
                Event::Message(_, text) => messages.push(text),
                Event::Answer { text } => turns.push((std::mem::take(&mut messages), text)),
                _ => anyhow::bail!("Invalid dialog history reference"),
            }
        }
        Ok(turns)
    }
}

fn remove_input(tx: &Transaction<'_>, dialog: &str, input: i64) -> Result<()> {
    let removed = tx
        .prepare_cached("DELETE FROM pending_commands WHERE dialog=? AND seq=?")?
        .execute(params![dialog, input])?;
    ensure!(removed == 1, "Selected command missing from queue");
    Ok(())
}

fn read_state(db: &Connection, dialog: &str) -> Result<Projection> {
    let json: String = db
        .prepare_cached("SELECT state FROM dialog_states WHERE dialog=?")?
        .query_row([dialog], |r| r.get(0))
        .context("Missing dialog projection")?;
    Ok(serde_json::from_str(&json)?)
}

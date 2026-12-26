//! Readable tables derived from the journal: dialogs, their messages and
//! provider pauses. Only the reducer writes them, together with the event.
use super::{EventStore, profiles, reducer};
use crate::{
    DialogId, Event, EventId, ProviderAvailability,
    dialog::{Command, Dialog, Mark, Pending},
};
use anyhow::{Context, Result, ensure};
use dialog_segment::Message;
use rusqlite::{Connection, Row, Transaction, params};

// Bump when these tables or the reducer change. They are rebuilt from the journal.
pub(super) const VERSION: i64 = 3;
const TABLES: [&str; 7] = [
    "messages",
    "cancels",
    "dialogs",
    "auth_profiles",
    "profile_names",
    "pause_sources",
    "provider_pauses",
];
const SCHEMA: &str = "
    CREATE TABLE dialogs (
        id TEXT PRIMARY KEY, created INTEGER NOT NULL REFERENCES events(seq),
        -- The last event that changed this row. A Remote asks for newer ones.
        version INTEGER NOT NULL,
        segment TEXT NOT NULL,
        -- The request without a confirmed result.
        attempt INTEGER REFERENCES events(seq), attempt_id TEXT,
        -- The last answered request and its answer in this segment.
        last_start INTEGER REFERENCES events(seq),
        answer INTEGER REFERENCES events(seq), answer_id TEXT,
        -- The event of the last summary.
        summary TEXT,
        blocked INTEGER NOT NULL DEFAULT 0,
        stop_pending INTEGER NOT NULL DEFAULT 0);
    CREATE INDEX dialog_versions ON dialogs(version);
    CREATE TABLE messages (
        seq INTEGER PRIMARY KEY REFERENCES events(seq), dialog TEXT NOT NULL REFERENCES dialogs(id),
        version INTEGER NOT NULL,
        -- Its position in the dialog, see rows::Key.
        place INTEGER NOT NULL,
        id TEXT NOT NULL,
        kind TEXT NOT NULL CHECK(kind IN ('message','answer','switch','notice')),
        status TEXT NOT NULL CHECK(status IN ('waiting','working','done','cancelled')),
        text TEXT,
        -- The answer that closed a message. An answer points to itself.
        answer INTEGER REFERENCES events(seq),
        -- The segment that answered, or the segment to switch to.
        segment TEXT,
        notice TEXT);
    CREATE INDEX message_places ON messages(dialog,place,seq);
    CREATE INDEX message_versions ON messages(dialog,version);
    CREATE INDEX message_status ON messages(dialog,status,seq);
    CREATE INDEX open_messages ON messages(dialog,seq) WHERE status IN ('waiting','working');
    -- Cancel requests without a result.
    CREATE TABLE cancels (
        seq INTEGER PRIMARY KEY REFERENCES events(seq), dialog TEXT NOT NULL REFERENCES dialogs(id),
        id TEXT NOT NULL, accepted INTEGER NOT NULL);
    CREATE TABLE auth_profiles (
        id TEXT PRIMARY KEY, state TEXT NOT NULL, revision INTEGER NOT NULL);
    CREATE TABLE profile_names (name TEXT PRIMARY KEY, profile_id TEXT NOT NULL);
    CREATE INDEX profile_aliases ON profile_names(profile_id);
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

/// Everything a scheduling pass needs, from one point in the journal.
#[derive(Default)]
pub(crate) struct Snapshot {
    pub through: i64,
    /// Dialogs with open work, oldest first.
    pub dialogs: Vec<(DialogId, Dialog)>,
    pub availability: ProviderAvailability,
    pub profiles: Vec<crate::AuthProfileState>,
}

impl ProjectionStore {
    pub(super) fn open(journal: EventStore) -> Result<Self> {
        let store = Self { journal };
        store.prepare()?;
        Ok(store)
    }

    /// The tables always match the journal, because both change in one
    /// transaction. Replay is needed only when their version changes.
    fn prepare(&self) -> Result<()> {
        let mut db = self.journal.db();
        let tx = db.transaction()?;
        if tx.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? == VERSION {
            return Ok(());
        }
        for table in TABLES {
            tx.execute_batch(&format!("DROP TABLE IF EXISTS {table}"))?;
        }
        tx.execute_batch(SCHEMA)?;
        let mut through = 0;
        loop {
            let page = self.journal.page_in(&tx, through, i64::MAX, 256)?;
            if page.is_empty() {
                break;
            }
            for record in page {
                through = record.seq;
                reducer::reduce(&tx, &record)
                    .with_context(|| format!("Projecting event {through}"))?;
            }
        }
        tx.pragma_update(None, "user_version", VERSION)?;
        Ok(tx.commit()?)
    }

    pub fn has_dialog(&self, id: DialogId) -> Result<bool> {
        Self::contains(&self.journal.db(), id)
    }

    pub(super) fn contains(db: &Connection, id: DialogId) -> Result<bool> {
        Ok(db
            .prepare_cached("SELECT 1 FROM dialogs WHERE id=?")?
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

    pub(super) fn answer_active(
        tx: &Transaction<'_>,
        id: DialogId,
        start: EventId,
    ) -> Result<bool> {
        Ok(tx
            .prepare_cached(
                "SELECT 1 FROM dialogs d WHERE id=? AND attempt_id=? AND blocked=0 AND EXISTS
                 (SELECT 1 FROM messages WHERE dialog=d.id AND status='working' AND kind='message')",
            )?
            .exists([id.to_string(), start.to_string()])?)
    }

    /// True while nothing can run in the dialog until an explicit retry.
    pub(super) fn send_blocked(tx: &Transaction<'_>, id: DialogId) -> Result<bool> {
        Ok(tx
            .prepare_cached("SELECT 1 FROM dialogs WHERE id=? AND blocked=1 AND attempt IS NULL")?
            .exists([id.to_string()])?)
    }

    pub(crate) fn snapshot(&self) -> Result<Snapshot> {
        let db = self.journal.db();
        let ids = db
            .prepare_cached(
                "SELECT id FROM dialogs WHERE id IN
                 (SELECT dialog FROM messages WHERE status IN ('waiting','working')
                  UNION SELECT dialog FROM cancels) ORDER BY created",
            )?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Snapshot {
            through: EventStore::last_seq(&db)?,
            dialogs: ids
                .into_iter()
                .map(|id| Ok((id.parse()?, read(&db, &id)?)))
                .collect::<Result<_>>()?,
            availability: availability(&db)?,
            profiles: profiles::states(&db)?,
        })
    }

    #[cfg(test)]
    pub(crate) fn dialog(&self, id: DialogId) -> Result<Dialog> {
        read(&self.journal.db(), &id.to_string())
    }

    /// Directory entries still pass through the same recipient checks as journal delivery.
    pub fn directory_entries(&self, recipient: crate::Recipient) -> Result<Vec<(DialogId, Event)>> {
        let db = self.journal.db();
        let mut q = db.prepare_cached(
            "SELECT e.seq,e.dialog,e.payload,e.event_id,e.created_at,e.caused_by,e.recipients
             FROM (SELECT created AS seq FROM dialogs UNION ALL SELECT seq FROM pause_sources) d
             JOIN events e ON e.seq=d.seq ORDER BY d.seq",
        )?;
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

    /// The selected messages, in the given order.
    pub(crate) fn messages(&self, id: DialogId, inputs: &[i64]) -> Result<Vec<Message>> {
        let db = self.journal.db();
        let dialog = id.to_string();
        let mut q = db.prepare_cached(
            "SELECT id,text FROM messages WHERE dialog=? AND seq=? AND kind='message'",
        )?;
        inputs
            .iter()
            .map(|seq| {
                let (id, text): (String, String) =
                    q.query_row(params![dialog, seq], |r| Ok((r.get(0)?, r.get(1)?)))?;
                Ok(Message {
                    id: id.parse()?,
                    text,
                })
            })
            .collect()
    }

    /// Completed turns of the current segment: grouped messages and their answer.
    pub(crate) fn history(&self, id: DialogId, d: &Dialog) -> Result<Vec<(Vec<String>, String)>> {
        let mut turns: Vec<_> = self
            .journal
            .initial_context(d.segment)?
            .into_iter()
            .map(|(user, answer)| (vec![user], answer))
            .collect();
        let db = self.journal.db();
        let mut q = db.prepare_cached(
            "SELECT kind,text FROM messages
             WHERE dialog=? AND segment=? AND answer<=? ORDER BY answer,seq",
        )?;
        let mut rows = q.query(params![
            id.to_string(),
            d.segment.to_string(),
            d.answer.map(|a| a.seq)
        ])?;
        let mut messages = Vec::new();
        while let Some(row) = rows.next()? {
            let text = row.get(1)?;
            if row.get_ref(0)?.as_str()? == "answer" {
                turns.push((std::mem::take(&mut messages), text));
            } else {
                messages.push(text);
            }
        }
        ensure!(messages.is_empty(), "Messages without their answer");
        Ok(turns)
    }
}

fn read(db: &Connection, id: &str) -> Result<Dialog> {
    let (mut dialog, profile) = db
        .prepare_cached(
            "SELECT d.segment,d.attempt,d.attempt_id,d.last_start,d.answer,d.answer_id,d.summary,
             d.blocked,d.stop_pending,b.profile_id,
             EXISTS(SELECT 1 FROM provider_pauses WHERE provider=b.profile_id)
             FROM dialogs d JOIN segment_bindings b ON b.dialog=d.id AND b.segment=d.segment
             WHERE d.id=?",
        )?
        .query_row([id], |r| {
            let dialog = Dialog {
                segment: uuid(r, 0)?.unwrap_or_default(),
                attempt: mark(r, 1)?,
                last_start: r.get(3)?,
                answer: mark(r, 4)?,
                summary: uuid(r, 6)?,
                blocked: r.get(7)?,
                stop_pending: r.get(8)?,
                profile_paused: r.get(10)?,
                ..Default::default()
            };
            Ok((dialog, r.get::<_, String>(9)?))
        })
        .context("Missing dialog")?;
    dialog.profile_stopped = profiles::read(db, &profile)?
        .as_ref()
        .is_none_or(profiles::stopped);
    let mut q = db.prepare_cached(
        "SELECT m.seq,e.event_id,m.id,m.kind='switch',m.status='working'
         FROM messages m JOIN events e ON e.seq=m.seq
         WHERE m.dialog=? AND m.status IN ('waiting','working') ORDER BY m.seq",
    )?;
    let mut rows = q.query([id])?;
    while let Some(r) = rows.next()? {
        dialog.queue.push(Pending {
            seq: r.get(0)?,
            id: uuid(r, 1)?.context("Missing event ID")?,
            command: if r.get(3)? {
                Command::Switch
            } else {
                Command::Message(uuid(r, 2)?.context("Missing message ID")?)
            },
            working: r.get(4)?,
        });
    }
    let mut q = db.prepare_cached("SELECT id,accepted FROM cancels WHERE dialog=? ORDER BY seq")?;
    let mut rows = q.query([id])?;
    while let Some(r) = rows.next()? {
        let command = uuid(r, 0)?.context("Missing command ID")?;
        if r.get(1)? {
            dialog.accepted_cancel = Some(command);
        } else {
            dialog.cancels.push(command);
        }
    }
    Ok(dialog)
}

fn uuid(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<EventId>> {
    row.get::<_, Option<String>>(index)?
        .map(|text| {
            text.parse().map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    index,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })
        })
        .transpose()
}

/// Two neighbouring columns: the position and the ID of one event.
fn mark(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<Mark>> {
    let seq: Option<i64> = row.get(index)?;
    Ok(seq
        .zip(uuid(row, index + 1)?)
        .map(|(seq, id)| Mark { seq, id }))
}

fn availability(db: &Connection) -> Result<ProviderAvailability> {
    let mut pauses = ProviderAvailability::default();
    let mut q = db.prepare_cached("SELECT provider,error,retry_at FROM provider_pauses")?;
    let mut rows = q.query([])?;
    while let Some(row) = rows.next()? {
        pauses.0.insert(
            row.get(0)?,
            (
                serde_json::from_str(row.get_ref(1)?.as_str()?)?,
                row.get(2)?,
            ),
        );
    }
    Ok(pauses)
}

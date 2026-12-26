//! A Remote's own copy of the rows it follows. It is a cache: Machine has the
//! original, so a damaged or outdated file is simply started over.
use anyhow::{Result, ensure};
use dialog_events::{
    DialogId,
    rows::{Batch, DialogRow, Held, Key, Known, MessageRow, Stretch},
};
use rusqlite::{Connection, OptionalExtension, params};
use std::{collections::HashSet, fs::File, os::unix::fs::OpenOptionsExt, path::Path};

const VERSION: i64 = 1;
const SCHEMA: &str = "
    DROP TABLE IF EXISTS known;
    DROP TABLE IF EXISTS dialogs;
    DROP TABLE IF EXISTS messages;
    DROP TABLE IF EXISTS feeds;
    CREATE TABLE known (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1), epoch TEXT NOT NULL, version INTEGER NOT NULL);
    CREATE TABLE dialogs (id TEXT PRIMARY KEY, created INTEGER NOT NULL, row TEXT NOT NULL);
    CREATE TABLE messages (
        seq INTEGER PRIMARY KEY, dialog TEXT NOT NULL, place INTEGER NOT NULL, row TEXT NOT NULL);
    CREATE INDEX message_places ON messages(dialog,place,seq);
    -- The loaded parts of a dialog and the version they are correct for.
    CREATE TABLE feeds (dialog TEXT PRIMARY KEY, version INTEGER NOT NULL, stretches TEXT NOT NULL);
";

/// A loaded part of a dialog. There is a hole between any two parts, and
/// before the first one unless it reaches the start.
#[derive(Debug, PartialEq)]
pub struct Piece {
    pub stretch: Stretch,
    pub rows: Vec<MessageRow>,
}

/// The newest loaded part of a dialog, cut to the requested number of rows.
#[derive(Debug, Default)]
pub struct Newest {
    /// In reading order.
    pub rows: Vec<MessageRow>,
    /// More rows of this part are stored here.
    pub more: bool,
    /// The part ends here, and what comes before it is not loaded.
    pub hole: Option<Key>,
    /// This part reaches the start of the dialog.
    pub start: bool,
}

pub struct Store {
    db: Connection,
    /// Dialogs that move with every batch of this connection.
    live: HashSet<DialogId>,
}

impl Store {
    /// Fails if another process has the file open.
    pub fn open(path: &Path) -> Result<Self> {
        File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        Self::prepare(Connection::open(path)?)
    }

    pub fn memory() -> Result<Self> {
        Self::prepare(Connection::open_in_memory()?)
    }

    fn prepare(db: Connection) -> Result<Self> {
        db.busy_timeout(std::time::Duration::ZERO)?;
        db.execute_batch(
            "PRAGMA locking_mode=EXCLUSIVE; PRAGMA synchronous=NORMAL; BEGIN EXCLUSIVE; COMMIT;",
        )?;
        if db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? != VERSION {
            db.execute_batch(&format!(
                "BEGIN; {SCHEMA} PRAGMA user_version={VERSION}; COMMIT;"
            ))?;
        }
        Ok(Self {
            db,
            live: HashSet::new(),
        })
    }

    /// Start a new connection. Nothing is live until Machine answers.
    pub fn known(&mut self) -> Result<Option<Known>> {
        self.live.clear();
        Ok(self
            .db
            .query_row("SELECT epoch,version FROM known", [], |r| {
                Ok(Known {
                    epoch: r.get(0)?,
                    version: r.get(1)?,
                })
            })
            .optional()?)
    }

    pub fn held(&self, dialog: DialogId) -> Result<Option<Held>> {
        let found: Option<(i64, String)> = self
            .db
            .prepare_cached("SELECT version,stretches FROM feeds WHERE dialog=?")?
            .query_row([dialog.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        found
            .map(|(version, stretches)| {
                Ok(Held {
                    version,
                    stretches: serde_json::from_str(&stretches)?,
                })
            })
            .transpose()
    }

    /// Everything in a batch changes together, so related rows never come from
    /// different moments and a crash leaves the previous version.
    pub fn apply(&mut self, batch: &Batch) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        if batch.reset {
            tx.execute_batch(
                "DELETE FROM known; DELETE FROM dialogs; DELETE FROM messages; DELETE FROM feeds;",
            )?;
        }
        if let Some(epoch) = &batch.epoch {
            tx.execute(
                "INSERT OR REPLACE INTO known VALUES(1,?,?)",
                params![epoch, batch.version],
            )?;
        }
        let moved = tx.execute("UPDATE known SET version=?", [batch.version])?;
        ensure!(moved == 1, "Rows before the greeting");
        for row in &batch.dialogs {
            tx.prepare_cached("INSERT OR REPLACE INTO dialogs VALUES(?,?,?)")?
                .execute(params![
                    row.id.to_string(),
                    row.created,
                    serde_json::to_string(row)?
                ])?;
        }
        for feed in &batch.feeds {
            let dialog = feed.dialog.to_string();
            for seq in &feed.gone {
                tx.prepare_cached("DELETE FROM messages WHERE seq=?")?
                    .execute([seq])?;
            }
            for row in &feed.rows {
                tx.prepare_cached("INSERT OR REPLACE INTO messages VALUES(?,?,?,?)")?
                    .execute(params![
                        row.key.seq,
                        dialog,
                        row.key.place,
                        serde_json::to_string(row)?
                    ])?;
            }
            tx.prepare_cached("INSERT OR REPLACE INTO feeds VALUES(?,?,?)")?
                .execute(params![
                    dialog,
                    batch.version,
                    serde_json::to_string(&feed.stretches)?
                ])?;
        }
        let fresh = batch.feeds.iter().map(|feed| feed.dialog);
        for dialog in self.live.iter().copied().chain(fresh.clone()) {
            tx.prepare_cached("UPDATE feeds SET version=? WHERE dialog=?")?
                .execute(params![batch.version, dialog.to_string()])?;
        }
        tx.commit()?;
        self.live.extend(fresh);
        Ok(())
    }

    /// Machine stopped sending this dialog. Its version stays where it is.
    pub fn leave(&mut self, dialog: DialogId) {
        self.live.remove(&dialog);
    }

    pub fn is_live(&self, dialog: DialogId) -> bool {
        self.live.contains(&dialog)
    }

    /// Oldest first.
    pub fn dialogs(&self) -> Result<Vec<DialogRow>> {
        self.db
            .prepare_cached("SELECT row FROM dialogs ORDER BY created")?
            .query_map([], |r| r.get::<_, String>(0))?
            .map(|row| Ok(serde_json::from_str(&row?)?))
            .collect()
    }

    pub fn dialog(&self, id: DialogId) -> Result<Option<DialogRow>> {
        let row: Option<String> = self
            .db
            .prepare_cached("SELECT row FROM dialogs WHERE id=?")?
            .query_row([id.to_string()], |r| r.get(0))
            .optional()?;
        Ok(row.map(|row| serde_json::from_str(&row)).transpose()?)
    }

    pub fn newest(&self, dialog: DialogId, limit: u32) -> Result<Newest> {
        let held = self.held(dialog)?.unwrap_or_default();
        let Some(Stretch { lo, .. }) = held.stretches.first() else {
            return Ok(Newest::default());
        };
        let mut query = self.db.prepare_cached(
            "SELECT row FROM messages WHERE dialog=? AND (place,seq)>=(?,?)
             ORDER BY place DESC,seq DESC LIMIT ?",
        )?;
        let mut rows = query
            .query_map(
                params![dialog.to_string(), lo.place, lo.seq, i64::from(limit) + 1],
                |r| r.get::<_, String>(0),
            )?
            .map(|row| Ok(serde_json::from_str(&row?)?))
            .collect::<Result<Vec<MessageRow>>>()?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        rows.reverse();
        Ok(Newest {
            rows,
            more,
            hole: (*lo > Key::START).then_some(*lo),
            start: *lo == Key::START,
        })
    }

    /// The loaded parts in reading order, oldest first.
    pub fn pieces(&self, dialog: DialogId) -> Result<Vec<Piece>> {
        let Some(held) = self.held(dialog)? else {
            return Ok(Vec::new());
        };
        let mut query = self.db.prepare_cached(
            "SELECT row FROM messages WHERE dialog=? AND (place,seq)>=(?,?) AND (place,seq)<=(?,?)
             ORDER BY place,seq",
        )?;
        let mut pieces = Vec::new();
        for stretch in held.stretches.into_iter().rev() {
            let Stretch { lo, hi } = stretch;
            let rows = query
                .query_map(
                    params![dialog.to_string(), lo.place, lo.seq, hi.place, hi.seq],
                    |r| r.get::<_, String>(0),
                )?
                .map(|row| Ok(serde_json::from_str(&row?)?))
                .collect::<Result<_>>()?;
            pieces.push(Piece { stretch, rows });
        }
        Ok(pieces)
    }
}

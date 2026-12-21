use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Segment {
    pub id: Uuid,
    pub agent: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Event {
    Created(Segment),
    Switch(Segment),
    Message(Uuid, String),
    Cancel,
    Retry,
    ProviderFailed {
        provider: String,
        error: dialog_segment::ProviderError,
        retry_at: Option<i64>,
    },
    ResumeProvider(String),
    AnswerStarted {
        segment: Uuid,
        messages: Vec<Uuid>,
    },
    SummaryStarted {
        segment: Uuid,
        covers_up_to: i64,
    },
    // Read-only compatibility for databases created before the checkpoint split.
    #[serde(rename = "Dispatched", skip_serializing)]
    LegacyStart {
        segment: Uuid,
        inputs: Vec<i64>,
        summary_for: Option<i64>,
    },
    Answer {
        text: String,
    },
    Summary {
        text: String,
        covers_up_to: i64,
    },
    Switched,
    Failed(String),
    Cancelled,
    Uncertain(String),
}

pub struct Record {
    pub seq: i64,
    pub dialog: Uuid,
    pub event: Event,
}

#[derive(Clone)]
pub struct DialogStore {
    db: Arc<Mutex<Connection>>,

    changes: watch::Sender<i64>,
    pub deltas: broadcast::Sender<(Uuid, i64, String)>,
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

        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        db.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;")
            .context("Cannot acquire exclusive access to the lab database")?;
        db.execute_batch("PRAGMA foreign_keys=ON;
          CREATE TABLE IF NOT EXISTS providers (id TEXT PRIMARY KEY, config TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS agents (id TEXT PRIMARY KEY, provider TEXT NOT NULL REFERENCES providers(id), instructions TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS events (seq INTEGER PRIMARY KEY, dialog TEXT NOT NULL, payload TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS driver_checkpoints (
              seq INTEGER PRIMARY KEY REFERENCES events(seq), payload TEXT NOT NULL);
          CREATE INDEX IF NOT EXISTS dialog_events ON events(dialog,seq);")?;
        let last = db.query_row("SELECT coalesce(max(seq),0) FROM events", [], |r| r.get(0))?;
        Ok(Self {
            db: Arc::new(Mutex::new(db)),

            changes: watch::channel(last).0,
            deltas: broadcast::channel(512).0,
        })
    }
    pub fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().expect("database lock poisoned")
    }
    pub fn subscribe(&self) -> watch::Receiver<i64> {
        self.changes.subscribe()
    }
    pub fn append(&self, dialog: Uuid, event: Event) -> Result<i64> {
        self.commit(dialog, event, None)
    }
    pub fn commit(&self, dialog: Uuid, event: Event, checkpoint: Option<String>) -> Result<i64> {
        let mut db = self.db();
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO events(dialog,payload) VALUES(?,?)",
            params![dialog.to_string(), serde_json::to_string(&event)?],
        )?;
        let seq = tx.last_insert_rowid();
        if let Some(data) = checkpoint {
            tx.execute(
                "INSERT INTO driver_checkpoints(seq,payload) VALUES(?,?)",
                params![seq, data],
            )?;
        }
        tx.commit()?;
        self.changes.send_replace(seq);
        Ok(seq)
    }

    pub fn checkpoint(&self, dialog: Uuid, seq: i64) -> Result<String> {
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
        let db = self.db();
        let mut q = db.prepare("SELECT seq,dialog,payload FROM events WHERE seq>? ORDER BY seq")?;
        let mut rows = q.query([after])?;
        let mut records = vec![];
        while let Some(row) = rows.next()? {
            records.push(Record {
                seq: row.get(0)?,
                dialog: row.get::<_, String>(1)?.parse()?,
                event: serde_json::from_str(&row.get::<_, String>(2)?)?,
            });
        }
        Ok(records)
    }
}

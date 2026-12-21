//! Loopback-only spike. Keep ephemeral continuation links out of durable history.
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::Mutex,
    time::Duration,
};
use tokio::{
    net::TcpStream,
    time::{Instant, timeout},
};
use tokio_tungstenite::{WebSocketStream, client_async, tungstenite::Message};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub profile: String,
    pub segment: String,
}

struct Link {
    socket: WebSocketStream<TcpStream>,
    generation: Uuid,
    parent: String,
    cursor: i64,
    idle_since: Instant,
}

pub struct Pool {
    db: Mutex<Connection>,
    ports: HashMap<String, u16>,
    max: usize,
    ttl: Duration,
    slots: Mutex<Slots>,
}

#[derive(Default)]
struct Slots {
    busy: HashSet<Key>,
    idle: HashMap<Key, Link>,
}

struct Lease<'a> {
    pool: &'a Pool,
    key: Key,
    // Only clean, successfully checkpointed sockets return to the pool.
    recycle: Option<Link>,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let mut slots = self.pool.slots.lock().unwrap();
        slots.busy.remove(&self.key);
        if let Some(mut link) = self.recycle.take() {
            link.idle_since = Instant::now();
            slots.idle.insert(self.key.clone(), link);
        }
    }
}

impl Pool {
    pub fn open(
        path: &Path,
        ports: HashMap<String, u16>,
        max: usize,
        ttl: Duration,
    ) -> Result<Self> {
        ensure!(max > 0, "capacity must be positive");
        let db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE;
            CREATE TABLE IF NOT EXISTS turns(
            cursor INTEGER PRIMARY KEY,profile TEXT NOT NULL,segment TEXT NOT NULL,
            message_id TEXT NOT NULL,input TEXT NOT NULL,output TEXT,
            UNIQUE(profile,segment,message_id));
            CREATE INDEX IF NOT EXISTS history ON turns(profile,segment,cursor);
            COMMIT;",
        )?;
        Ok(Self {
            db: Mutex::new(db),
            ports,
            max,
            ttl,
            slots: Mutex::default(),
        })
    }

    /// Also called by checkout. A host can call this from its own idle timer.
    pub fn reap(&self) {
        self.slots
            .lock()
            .unwrap()
            .idle
            .retain(|_, l| l.idle_since.elapsed() < self.ttl);
    }

    fn lease(&self, key: &Key) -> Result<(Lease<'_>, Option<Link>)> {
        self.reap();
        let mut slots = self.slots.lock().unwrap();
        ensure!(!slots.busy.contains(key), "same segment busy");
        ensure!(slots.busy.len() < self.max, "pool busy");
        let idle = slots.idle.remove(key);
        if slots.busy.len() + slots.idle.len() >= self.max {
            let victim = slots
                .idle
                .iter()
                .min_by_key(|(_, l)| l.idle_since)
                .unwrap()
                .0
                .clone();
            slots.idle.remove(&victim);
        }
        slots.busy.insert(key.clone());
        Ok((
            Lease {
                pool: self,
                key: key.clone(),
                recycle: None,
            },
            idle,
        ))
    }

    fn history(&self, key: &Key) -> Result<Vec<Value>> {
        let db = self.db.lock().unwrap();
        let mut query=db.prepare("SELECT input,output FROM turns WHERE profile=? AND segment=? AND output IS NOT NULL ORDER BY cursor")?;
        let mut rows = query.query(params![key.profile, key.segment])?;
        let mut items = vec![];
        while let Some(row) = rows.next()? {
            items.push(serde_json::from_str::<Value>(&row.get::<_, String>(0)?)?);
            items.extend(serde_json::from_str::<Vec<Value>>(
                &row.get::<_, String>(1)?,
            )?);
        }
        Ok(items)
    }

    pub async fn send(&self, key: &Key, id: &str, text: &str) -> Result<Value> {
        let port = *self.ports.get(&key.profile).context("unknown profile")?;
        let input = json!({"role":"user","content":text});
        let (mut lease, idle) = self.lease(key)?;
        let cursor = {
            let db = self.db.lock().unwrap();
            if let Some((saved, answer)) = db
                .query_row(
                    "SELECT input,output FROM turns WHERE profile=? AND segment=? AND message_id=?",
                    params![key.profile, key.segment, id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
                )
                .optional()?
            {
                ensure!(
                    serde_json::from_str::<Value>(&saved)? == input,
                    "message ID conflict"
                );
                lease.recycle = idle;
                return Ok(serde_json::from_str(&answer.context("delivery unknown")?)?);
            }
            db.query_row("SELECT coalesce(max(cursor),0) FROM turns WHERE profile=? AND segment=? AND output IS NOT NULL",params![key.profile,key.segment],|r|r.get::<_,i64>(0))?
        };

        let uncertain: bool = self.db.lock().unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM turns WHERE profile=? AND segment=? AND output IS NULL)",
            params![key.profile, key.segment],
            |r| r.get(0),
        )?;
        ensure!(!uncertain, "delivery unknown");
        let mut link = match idle.filter(|l| l.cursor == cursor) {
            Some(link) => link,
            None => {
                let tcp = TcpStream::connect(("127.0.0.1", port)).await?;
                let (socket, _) =
                    client_async(format!("ws://127.0.0.1:{port}/v1/responses"), tcp).await?;
                Link {
                    socket,
                    generation: Uuid::new_v4(),
                    parent: String::new(),
                    cursor,
                    idle_since: Instant::now(),
                }
            }
        };
        let seq = {
            let db = self.db.lock().unwrap();
            db.execute(
                "INSERT INTO turns(profile,segment,message_id,input) VALUES(?,?,?,?)",
                params![key.profile, key.segment, id, input.to_string()],
            )?;
            db.last_insert_rowid()
        };
        let mut incremental = !link.parent.is_empty();
        let mut progress = false;
        loop {
            let mut frame = json!({"type":"response.create","store":false,"model":"fake"});
            let mut items = if incremental {
                frame["previous_response_id"] = json!(link.parent);
                vec![]
            } else {
                self.history(key)?
            };
            items.push(input.clone());
            frame["input"] = json!(items);
            link.socket
                .send(Message::text(frame.to_string()))
                .await
                .context("delivery unknown")?;
            loop {
                let msg = timeout(Duration::from_secs(3), link.socket.next())
                    .await
                    .context("delivery unknown")?
                    .context("delivery unknown")?
                    .context("delivery unknown")?;
                if msg.is_ping() || msg.is_pong() {
                    continue;
                }
                let event: Value =
                    serde_json::from_str(msg.to_text().context("delivery unknown")?)?;
                match event["type"].as_str() {
                    Some("error")
                        if incremental
                            && !progress
                            && event["error"]["code"] == "previous_response_not_found" =>
                    {
                        incremental = false;
                        break;
                    }
                    Some("response.completed") => {
                        let response = &event["response"];
                        let out = &response["output"];
                        ensure!(out.is_array(), "missing output");
                        link.parent = response["id"].as_str().context("missing parent")?.into();
                        link.cursor = seq;
                        self.db.lock().unwrap().execute(
                            "UPDATE turns SET output=? WHERE cursor=?",
                            params![out.to_string(), seq],
                        )?;
                        lease.recycle = Some(link);
                        return Ok(out.clone());
                    }
                    Some("error" | "response.failed" | "response.incomplete") => {
                        bail!("request unresolved")
                    }
                    _ => progress = true,
                }
            }
        }
    }

    pub fn connection_id(&self, key: &Key) -> Option<Uuid> {
        self.slots
            .lock()
            .unwrap()
            .idle
            .get(key)
            .map(|l| l.generation)
    }
}

#[cfg(test)]
mod tests;

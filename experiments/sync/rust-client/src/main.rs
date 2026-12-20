//! Rust PowerSync client for the Meissa sync experiment.
//!
//! Reads commands from stdin, prints events on stdout (same protocol as the Kotlin client):
//!   say <text> | burst <n> <tag> | ping <n> <interval_ms> | offline | online | count | quit
//! Events: ROW, LAT, COUNT, STATUS, READY.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use futures_lite::StreamExt;
use powersync::{
    env::PowerSyncEnvironment,
    error::PowerSyncError,
    schema::{Column, Schema, Table},
    Authenticator, ConnectionPool, MutationUploader, PowerSyncDatabase, SyncOptions, UpdateType,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, BufReader};

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}

fn arg(name: &str, env: &str) -> String {
    let argv: Vec<String> = std::env::args().collect();
    argv.iter()
        .position(|a| a == name)
        .and_then(|i| argv.get(i + 1).cloned())
        .or_else(|| std::env::var(env).ok())
        .unwrap_or_else(|| panic!("missing {name} / {env}"))
}

#[derive(Deserialize)]
struct TokenResponse {
    token: String,
    endpoint: String,
    expires_at: u64,
}

#[derive(Clone)]
struct Connector {
    backend: String,
    user: String,
    http: reqwest::Client,
    cached: Arc<Mutex<Option<Arc<String>>>>,
    expires_at: Arc<Mutex<u64>>,
}

impl Connector {
    async fn fetch(&self) -> Result<TokenResponse, PowerSyncError> {
        Ok(self
            .http
            .get(format!("{}/token?user={}", self.backend, self.user))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
}

#[async_trait]
impl Authenticator for Connector {
    async fn resolve_credentials(&self) -> Result<Arc<String>, PowerSyncError> {
        let valid = *self.expires_at.lock().unwrap() > now_ms() / 1000 + 60;
        if valid {
            if let Some(t) = self.cached.lock().unwrap().clone() {
                return Ok(t);
            }
        }
        let r = self.fetch().await?;
        let t = Arc::new(r.token);
        *self.cached.lock().unwrap() = Some(t.clone());
        *self.expires_at.lock().unwrap() = r.expires_at;
        Ok(t)
    }

    fn invalidate_credentials(&self) {
        *self.cached.lock().unwrap() = None;
    }
}

#[derive(Serialize)]
struct Entry {
    op: UpdateType,
    table: String,
    id: String,
    data: Option<Map<String, Value>>,
}

/// Uploader holding the database handle.
struct Uploader {
    db: PowerSyncDatabase,
    conn: Connector,
}

#[async_trait]
impl MutationUploader for Uploader {
    async fn upload(&self) -> Result<(), PowerSyncError> {
        let mut txs = self.db.crud_transactions();
        let mut entries = vec![];
        let mut last = None;
        while let Some(mut tx) = txs.try_next().await? {
            for c in std::mem::take(&mut tx.crud) {
                entries.push(Entry { op: c.update_type, table: c.table, id: c.id, data: c.data });
            }
            last = Some(tx);
            if entries.len() >= 500 {
                break;
            }
        }
        let Some(last) = last else { return Ok(()) };

        let token = self.conn.resolve_credentials().await?;
        let resp = self
            .conn
            .http
            .post(format!("{}/upload", self.conn.backend))
            .bearer_auth(token.as_str())
            .json(&json!({ "batch": entries }))
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            if status == 401 {
                self.conn.invalidate_credentials();
            }
            let body = resp.text().await.unwrap_or_default();
            return Err(PowerSyncError::upload_error(std::io::Error::other(format!(
                "upload failed: {status} {body}"
            ))));
        }
        last.complete().await
    }
}

fn schema() -> Schema {
    let mut s = Schema::default();
    s.tables.push(Table::create(
        "exp_sync_records",
        vec![
            Column::text("author_id"),
            Column::text("dialog_id"),
            Column::text("type"),
            Column::text("data"),
            Column::text("created_at"),
            Column::integer("server_seq"),
        ],
        |_| {},
    ));
    s
}

struct Row {
    id: String,
    author_id: String,
    kind: String,
    data: String,
    server_seq: Option<i64>,
}

fn emit(line: String) {
    println!("{line}");
}

#[tokio::main]
async fn main() {
    PowerSyncEnvironment::powersync_auto_extension().expect("load core extension");

    let name = arg("--name", "CLIENT_NAME");
    let db_path = arg("--db", "CLIENT_DB");
    let user = arg("--user", "MEISSA_TEST_USER");
    let backend = arg("--backend", "MEISSA_BACKEND_URL");

    let pool = ConnectionPool::open(&db_path).expect("open sqlite");
    let env = PowerSyncEnvironment::custom(reqwest::Client::new(), pool, PowerSyncEnvironment::tokio());
    let db = PowerSyncDatabase::new(env, schema());

    let conn = Connector {
        backend,
        user: user.clone(),
        http: reqwest::Client::new(),
        cached: Arc::default(),
        expires_at: Arc::default(),
    };
    let endpoint = conn.fetch().await.expect("fetch token (is the backend running?)").endpoint;
    let options = SyncOptions::new(&endpoint, conn.clone(), Uploader { db: db.clone(), conn: conn.clone() });
    db.connect(options.clone()).await;

    // Live watch: print every row once.
    let watch_db = db.clone();
    let watch_name = name.clone();
    tokio::spawn(async move {
        let mut seen: HashSet<String> = HashSet::new();
        let mut stream = Box::pin(watch_db.watch_statement(
            "SELECT id, author_id, type, data, server_seq FROM exp_sync_records ORDER BY created_at, id".into(),
            (),
            |stmt, _| {
                let rows = stmt.query_map([], |r| {
                    Ok(Row {
                        id: r.get(0)?,
                        author_id: r.get(1)?,
                        kind: r.get(2)?,
                        data: r.get(3)?,
                        server_seq: r.get(4)?,
                    })
                })?;
                Ok(rows.collect::<Result<Vec<_>, _>>()?)
            },
        ));
        while let Some(rows) = stream.next().await {
            let Ok(rows) = rows else { continue };
            let seen_at = now_ms();
            for r in rows {
                if !seen.insert(r.id.clone()) {
                    continue;
                }
                emit(format!("ROW {} {} {} {}", r.id, r.kind, r.server_seq.map_or("-".into(), |s| s.to_string()), r.data));
                if let Ok(d) = serde_json::from_str::<Value>(&r.data) {
                    let from_other = d.get("src").and_then(|v| v.as_str()).is_some_and(|s| s != watch_name);
                    if let (true, Some(sent)) = (from_other, d.get("sent_ms").and_then(|v| v.as_u64())) {
                        emit(format!("LAT {} {}", r.id, seen_at.saturating_sub(sent)));
                    }
                }
                let _ = r.author_id;
            }
        }
    });

    // Print sync status changes.
    let status_db = db.clone();
    tokio::spawn(async move {
        let mut last = String::new();
        let mut s = Box::pin(status_db.watch_status());
        while let Some(st) = s.next().await {
            let line = format!(
                "STATUS connected={} uploading={} downloading={}{}",
                st.is_connected(),
                st.is_uploading(),
                st.is_downloading(),
                st.any_error().map(|e| format!(" error={e}")).unwrap_or_default()
            );
            if line != last {
                emit(line.clone());
                last = line;
            }
        }
    });

    emit(format!("READY {name}"));

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let line = line.trim().to_string();
        let (cmd, rest) = line.split_once(' ').unwrap_or((line.as_str(), ""));
        match cmd {
            "say" => insert(&db, &user, &name, json!({ "text": rest })).await,
            "burst" => {
                let (n, tag) = rest.split_once(' ').unwrap_or((rest, "b"));
                for i in 0..n.parse::<usize>().unwrap_or(0) {
                    insert(&db, &user, &name, json!({ "text": format!("{tag}-{name}-{i}"), "src": name })).await;
                }
            }
            "ping" => {
                let mut it = rest.split(' ');
                let n: usize = it.next().and_then(|v| v.parse().ok()).unwrap_or(10);
                let gap: u64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(500);
                for i in 0..n {
                    insert(&db, &user, &name, json!({ "text": format!("ping-{i}"), "src": name, "sent_ms": now_ms() })).await;
                    tokio::time::sleep(Duration::from_millis(gap)).await;
                }
                emit(format!("DONE ping {n}"));
            }
            "offline" => db.disconnect().await,
            "online" => db.connect(options.clone()).await,
            "count" => {
                let c = db.reader().await.unwrap();
                let (n, d): (i64, i64) = c
                    .query_row("SELECT count(*), count(DISTINCT id) FROM exp_sync_records", [], |r| Ok((r.get(0)?, r.get(1)?)))
                    .unwrap();
                emit(format!("COUNT {n} {d}"));
            }
            "quit" => break,
            "" => {}
            other => emit(format!("ERR unknown command {other}")),
        }
    }
    db.disconnect().await;
}

async fn insert(db: &PowerSyncDatabase, user: &str, name: &str, mut data: Value) {
    if data.get("src").is_none() {
        data["src"] = json!(name);
    }
    let id = uuid::Uuid::now_v7().to_string();
    let created = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let w = db.writer().await.expect("writer");
    w.execute(
        "INSERT INTO exp_sync_records (id, author_id, dialog_id, type, data, created_at) VALUES (?, ?, NULL, 'message', ?, ?)",
        rusqlite::params![id, user, data.to_string(), created],
    )
    .expect("insert");
}

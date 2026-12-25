//! A Remote keeps rows from Machine and its own unsent commands apart. A read
//! runs the commands over the rows, looks, and rolls them back.
use crate::feed::{self, Key, Page, Range};
use crate::machine::select;
use crate::query::Query;
use crate::table::{self, Object, Op, Tables, meta, set_meta, sql_name};
use crate::wire::{Batch, Up, line};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{BufRead, BufReader, Write as _};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Unsent rows sort after everything Machine has numbered.
const UNSENT: i64 = 1 << 52;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Machine never answered this query. These are only rows that happen to be here.
    Partial,
    /// A full answer as of the last connection.
    Cached,
    Live,
}

#[derive(Clone, Debug)]
pub struct Answer {
    pub rows: Vec<Object>,
    pub state: State,
    /// False if an unsent command may depend on rows that are not here.
    pub exact: bool,
}

/// A stretch of a feed with nothing missing inside.
#[derive(Clone, Debug)]
pub struct Piece {
    pub range: Range,
    pub rows: Vec<Object>,
}

/// Loaded stretches, newest first. There is a hole between any two of them, and
/// after the last one if its `lo` is set.
#[derive(Clone, Debug)]
pub struct Feed {
    pub pieces: Vec<Piece>,
    pub state: State,
    pub exact: bool,
    /// The version of the data, or nothing if the feed has yet to catch up.
    pub version: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    pub seq: i64,
    pub table: String,
    pub action: String,
    pub args: Object,
}

struct Inner {
    db: Connection,
    tables: Tables,
    id: String,
    stream: Option<UnixStream>,
    /// Subscriptions answered on this connection.
    live: HashSet<i64>,
    /// Pages asked for and not answered yet: number, feed, page.
    pages: Vec<(i64, i64, Page)>,
    /// How many rows of closed feeds may stay.
    keep: i64,
    generation: u64,
    received: u64,
    sent: u64,
    error: Option<String>,
}

#[derive(Clone)]
pub struct Remote(Arc<(Mutex<Inner>, Condvar)>);

impl Remote {
    pub fn open(path: &Path) -> Result<Self> {
        let db = table::open(path)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS sub (id INTEGER PRIMARY KEY AUTOINCREMENT, tab TEXT NOT NULL, query TEXT NOT NULL, answered INTEGER NOT NULL DEFAULT 0, error TEXT,
               -- Machine knows a subscription by this number. Opening a feed again takes a new one.
               wire INTEGER UNIQUE NOT NULL,
               -- Page size, or 0 if this is not a feed.
               feed INTEGER NOT NULL DEFAULT 0, ranges TEXT NOT NULL DEFAULT '[]', open INTEGER NOT NULL DEFAULT 1,
               -- The version of a feed that was closed. Empty while it moves with the rest.
               at INTEGER, closed INTEGER);
             CREATE UNIQUE INDEX IF NOT EXISTS sub_query ON sub(query, feed>0);
             CREATE TABLE IF NOT EXISTS member (sub INTEGER, id TEXT, PRIMARY KEY(sub,id)) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS member_id ON member(id);
             CREATE TABLE IF NOT EXISTS outbox (seq INTEGER PRIMARY KEY AUTOINCREMENT, tab TEXT NOT NULL, action TEXT NOT NULL, args TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS failed (seq INTEGER PRIMARY KEY, error TEXT NOT NULL);",
        )?;
        let id = match meta(&db, "remote")? {
            Some(id) => id,
            None => {
                let id = format!("{:016x}", fastrand::u64(..));
                set_meta(&db, "remote", &id)?;
                id
            }
        };
        let inner = Inner {
            tables: table::load(&db)?,
            db,
            id,
            stream: None,
            live: HashSet::new(),
            pages: Vec::new(),
            keep: 50_000,
            generation: 0,
            received: 0,
            sent: 0,
            error: None,
        };
        Ok(Self(Arc::new((Mutex::new(inner), Condvar::new()))))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.0.lock().unwrap()
    }

    /// Say what we have and send every unconfirmed command again, in order.
    pub fn connect(&self, path: &Path) -> Result<()> {
        let stream = UnixStream::connect(path)?;
        let reader = stream.try_clone()?;
        let generation = {
            let inner = &mut *self.lock();
            inner.drop_stream();
            inner.generation += 1;
            inner.stream = Some(stream);
            inner.greet()?;
            inner.generation
        };
        let remote = self.clone();
        std::thread::spawn(move || {
            let result = remote.listen(generation, reader);
            let inner = &mut *remote.lock();
            if inner.generation == generation {
                inner.drop_stream();
                inner.error = result.err().map(|e| format!("{e:#}"));
            }
            remote.0.1.notify_all();
        });
        Ok(())
    }

    fn listen(&self, generation: u64, stream: UnixStream) -> Result<()> {
        let mut reader = BufReader::new(stream);
        let mut text = Vec::new();
        loop {
            text.clear();
            if reader.read_until(b'\n', &mut text)? == 0 || text.last() != Some(&b'\n') {
                return Ok(());
            }
            let batch: Batch = serde_json::from_slice(&text)?;
            let inner = &mut *self.lock();
            if inner.generation != generation {
                return Ok(());
            }
            inner.received += text.len() as u64;
            inner.apply(batch)?;
            self.0.1.notify_all();
        }
    }

    pub fn disconnect(&self) {
        let inner = &mut *self.lock();
        inner.generation += 1;
        inner.drop_stream();
        self.0.1.notify_all();
    }

    pub fn connected(&self) -> bool {
        self.lock().stream.is_some()
    }

    /// A protocol error, as opposed to a lost connection.
    pub fn error(&self) -> Option<String> {
        self.lock().error.clone()
    }

    pub fn subscribe(&self, query: &Query) -> Result<()> {
        self.lock().subscribe(query)
    }

    pub fn unsubscribe(&self, query: &Query) -> Result<()> {
        self.lock().unsubscribe(query)
    }

    /// Open a long list. The limit is the size of the first page.
    pub fn open_feed(&self, query: &Query) -> Result<()> {
        self.lock().open_feed(query)
    }

    /// Stop updates and keep the rows, so that the feed opens without a network.
    pub fn close_feed(&self, query: &Query) -> Result<()> {
        self.lock().close_feed(query)
    }

    /// Fill a hole from one of its sides, or load both sides of a place found by
    /// a search. Lost on a restart, because the screen asks again.
    pub fn load(&self, query: &Query, from: &Key, older: bool, limit: u32) -> Result<()> {
        let page = Page {
            from: Some(from.clone()),
            older,
            limit,
        };
        self.lock().load(query, page)
    }

    pub fn read_feed(&self, query: &Query) -> Result<Feed> {
        self.lock().read_feed(query)
    }

    /// Set how many rows of closed feeds may stay. The oldest feeds go first.
    pub fn keep_closed(&self, rows: i64) -> Result<()> {
        let inner = &mut *self.lock();
        inner.keep = rows;
        inner.trim()
    }

    /// Save a command. It counts from this moment, connected or not.
    pub fn call(&self, table: &str, action: &str, args: Value) -> Result<i64> {
        let Value::Object(args) = args else {
            anyhow::bail!("Arguments must be an object");
        };
        let inner = &mut *self.lock();
        let known = inner
            .tables
            .get(table)
            .and_then(|t| t.actions.get(action))
            .with_context(|| format!("No action '{table}.{action}'"))?;
        known.check(&args)?;
        inner.db.execute(
            "INSERT INTO outbox(tab,action,args) VALUES(?,?,?)",
            params![table, action, serde_json::to_string(&args)?],
        )?;
        let seq = inner.db.last_insert_rowid();
        let call = Up::Call {
            seq,
            oldest: inner.oldest()?,
            table: table.into(),
            action: action.into(),
            args,
        };
        inner.send(&call);
        self.0.1.notify_all();
        Ok(seq)
    }

    pub fn read(&self, query: &Query) -> Result<Answer> {
        self.lock().read(query)
    }

    /// Several queries over one version of the data.
    pub fn read_all(&self, queries: &[Query]) -> Result<Vec<Answer>> {
        let inner = self.lock();
        queries.iter().map(|q| inner.read(q)).collect()
    }

    pub fn pending(&self) -> Result<Vec<Pending>> {
        self.lock().pending()
    }

    pub fn failures(&self) -> Result<BTreeMap<i64, String>> {
        let inner = self.lock();
        let mut query = inner.db.prepare("SELECT seq,error FROM failed")?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Bytes read and written since the last call.
    pub fn traffic(&self) -> (u64, u64) {
        let inner = &mut *self.lock();
        let out = (inner.received, inner.sent);
        (inner.received, inner.sent) = (0, 0);
        out
    }

    pub fn stored_rows(&self, table: &str) -> Result<i64> {
        let inner = self.lock();
        if !inner.tables.contains_key(table) {
            return Ok(0);
        }
        let sql = format!("SELECT count(*) FROM {}", sql_name(table));
        Ok(inner.db.query_row(&sql, [], |r| r.get(0))?)
    }

    /// Wait until every subscription is live and every command is confirmed.
    pub fn settle(&self) -> Result<()> {
        self.wait(|inner| {
            let open: i64 = inner.db.query_row(
                "SELECT (SELECT count(*) FROM sub WHERE error IS NULL AND open=1 AND (answered=0 OR at IS NOT NULL))+(SELECT count(*) FROM outbox)",
                [], |r| r.get(0))?;
            Ok(open == 0 && inner.pages.is_empty() && inner.stream.is_some())
        })
    }

    pub fn wait_live(&self, query: &Query) -> Result<()> {
        self.wait(|inner| Ok(inner.read(query)?.state == State::Live))
    }

    /// Reached only if a change up to that version concerned this Remote.
    pub fn wait_version(&self, version: i64) -> Result<()> {
        self.wait(|inner| Ok(inner.version()? >= version))
    }

    pub fn wait_confirmed(&self, seq: i64) -> Result<()> {
        self.wait(|inner| Ok(inner.oldest()? > seq))
    }

    fn wait(&self, ready: impl Fn(&Inner) -> Result<bool>) -> Result<()> {
        let end = Instant::now() + Duration::from_secs(20);
        let mut guard = self.lock();
        while !ready(&guard)? {
            let left = end.saturating_duration_since(Instant::now());
            ensure!(!left.is_zero(), "Timed out. {:?}", guard.error);
            guard = self.0.1.wait_timeout(guard, left).unwrap().0;
        }
        Ok(())
    }
}

impl Inner {
    fn drop_stream(&mut self) {
        self.live.clear();
        if let Some(stream) = self.stream.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    /// A failed write means the connection is dying. Everything is sent again later.
    fn send(&mut self, up: &Up) {
        if let Some(stream) = &mut self.stream {
            let text = line(up);
            self.sent += text.len() as u64;
            let _ = stream.write_all(&text);
        }
    }

    fn version(&self) -> Result<i64> {
        Ok(meta(&self.db, "version")?.unwrap_or(0))
    }

    /// The first unconfirmed command, or the next one if there is none.
    fn oldest(&self) -> Result<i64> {
        Ok(self.db.query_row(
            "SELECT coalesce((SELECT min(seq) FROM outbox),(SELECT seq+1 FROM sqlite_sequence WHERE name='outbox'),1)",
            [], |r| r.get(0))?)
    }

    fn pending(&self) -> Result<Vec<Pending>> {
        let mut query = self
            .db
            .prepare_cached("SELECT seq,tab,action,args FROM outbox ORDER BY seq")?;
        let rows = query.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, String>(3)?))
        })?;
        rows.map(|row| {
            let (seq, table, action, args) = row?;
            Ok(Pending {
                seq,
                table,
                action,
                args: serde_json::from_str(&args)?,
            })
        })
        .collect()
    }

    fn greet(&mut self) -> Result<()> {
        let hello = Up::Hello {
            remote: self.id.clone(),
            epoch: meta(&self.db, "epoch")?,
            oldest: self.oldest()?,
        };
        self.send(&hello);
        let subs: Vec<(i64, String, bool, bool)> = {
            let mut query = self.db.prepare(
                "SELECT id,query,answered,feed>0 FROM sub WHERE error IS NULL AND open=1 ORDER BY answered DESC,id",
            )?;
            let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (sub, query, answered, feed) in subs {
            let query = serde_json::from_str(&query)?;
            if feed {
                self.ask_feed(sub, query)?;
            } else {
                self.ask(sub, query, answered)?;
            }
        }
        for (number, sub, page) in self.pages.clone() {
            self.send_page(number, sub, page)?;
        }
        self.send(&Up::Ready);
        for call in self.pending()? {
            let oldest = self.oldest()?;
            self.send(&Up::Call {
                seq: call.seq,
                oldest,
                table: call.table,
                action: call.action,
                args: call.args,
            });
        }
        Ok(())
    }

    fn subscribe(&mut self, query: &Query) -> Result<()> {
        let text = serde_json::to_string(query)?;
        if self.find(&text, false)?.is_none() {
            let wire = self.number()?;
            self.db.execute(
                "INSERT INTO sub(tab,query,wire) VALUES(?,?,?)",
                params![query.table, text, wire],
            )?;
            self.ask(self.db.last_insert_rowid(), query.clone(), false)?;
        }
        Ok(())
    }

    fn find(&self, text: &str, feed: bool) -> Result<Option<i64>> {
        Ok(self
            .db
            .prepare_cached("SELECT id FROM sub WHERE query=? AND (feed>0)=?")?
            .query_row(params![text, feed], |r| r.get(0))
            .optional()?)
    }

    /// Numbers for subscriptions, pages and the order in which feeds were closed.
    fn number(&self) -> Result<i64> {
        let next = meta::<i64>(&self.db, "number")?.unwrap_or(0) + 1;
        set_meta(&self.db, "number", next)?;
        Ok(next)
    }

    fn wire(&self, sub: i64) -> Result<i64> {
        Ok(self
            .db
            .prepare_cached("SELECT wire FROM sub WHERE id=?")?
            .query_row([sub], |r| r.get(0))?)
    }

    fn open_feed(&mut self, query: &Query) -> Result<()> {
        let size = query.limit.context("A feed needs a page size")?;
        ensure!((1..=1000).contains(&size), "A page has 1 to 1,000 rows");
        feed::column(query)?;
        let query = plain(query);
        let text = serde_json::to_string(&query)?;
        let wire = self.number()?;
        let sub = match self.find(&text, true)? {
            Some(sub) => {
                // An answer to the previous opening may still be on its way. It
                // continues from a version this copy never reached.
                let opened = self.db.execute(
                    "UPDATE sub SET open=1,wire=?,feed=? WHERE id=? AND open=0",
                    params![wire, size, sub],
                )?;
                if opened == 0 {
                    return Ok(());
                }
                sub
            }
            None => {
                self.db.execute(
                    "INSERT INTO sub(tab,query,wire,feed) VALUES(?,?,?,?)",
                    params![query.table, text, wire, size],
                )?;
                self.db.last_insert_rowid()
            }
        };
        self.ask_feed(sub, query)
    }

    fn ask_feed(&mut self, sub: i64, mut query: Query) -> Result<()> {
        let (wire, size, ranges, at, answered) = self.db.query_row(
            "SELECT wire,feed,ranges,at,answered FROM sub WHERE id=?",
            [sub],
            |r| {
                let ranges: String = r.get(2)?;
                Ok((r.get(0)?, r.get(1)?, ranges, r.get(3)?, r.get(4)?))
            },
        )?;
        let at: Option<i64> = at;
        let mut ranges: Vec<Range> = serde_json::from_str(&ranges)?;
        // Close the open end at the newest row here. Machine sends the newest page
        // anyway, and what lies between can wait until someone scrolls there.
        if let Some(first) = ranges.first_mut().filter(|r| r.hi.is_none()) {
            let newest = feed::within(&query, std::slice::from_ref(first))?.limit(1);
            match select(&self.db, &self.tables, &newest)?.first() {
                Some(row) => first.hi = Some(key(&query, row)?),
                None => drop(ranges.remove(0)),
            }
        }
        query.limit = Some(size);
        let since = match (answered, at) {
            (false, _) => 0,
            (true, Some(at)) => at,
            (true, None) => self.version()?,
        };
        self.send(&Up::Subscribe {
            sub: wire,
            query,
            since,
            have: Vec::new(),
            ranges: Some(ranges),
        });
        Ok(())
    }

    fn load(&mut self, query: &Query, page: Page) -> Result<()> {
        ensure!(
            (1..=1000).contains(&page.limit),
            "A page has 1 to 1,000 rows"
        );
        let text = serde_json::to_string(&plain(query))?;
        let sub = self.find(&text, true)?.context("Open the feed first")?;
        let open: bool = self
            .db
            .query_row("SELECT open FROM sub WHERE id=?", [sub], |r| r.get(0))?;
        ensure!(open, "Open the feed first");
        // The same hole can stay on the screen for a while.
        if self.pages.iter().any(|(_, s, p)| *s == sub && *p == page) {
            return Ok(());
        }
        let number = self.number()?;
        self.pages.push((number, sub, page.clone()));
        self.send_page(number, sub, page)
    }

    fn send_page(&mut self, number: i64, sub: i64, page: Page) -> Result<()> {
        let sub = self.wire(sub)?;
        self.send(&Up::Page { sub, number, page });
        Ok(())
    }

    fn close_feed(&mut self, query: &Query) -> Result<()> {
        let text = serde_json::to_string(&plain(query))?;
        let Some(sub) = self.find(&text, true)? else {
            return Ok(());
        };
        let wire = self.wire(sub)?;
        // It stops here while other queries move on, so it needs its own version.
        self.db.execute(
            "UPDATE sub SET open=0,at=coalesce(at,?),closed=? WHERE id=? AND open=1",
            params![self.version()?, self.number()?, sub],
        )?;
        self.live.remove(&sub);
        self.pages.retain(|(_, s, _)| *s != sub);
        self.send(&Up::Unsubscribe { sub: wire });
        self.trim()
    }

    fn trim(&mut self) -> Result<()> {
        loop {
            let (rows, oldest): (i64, Option<i64>) = self.db.query_row(
                "SELECT (SELECT count(*) FROM member m JOIN sub s ON s.id=m.sub WHERE s.open=0),
                        (SELECT id FROM sub WHERE open=0 ORDER BY closed LIMIT 1)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            match oldest {
                Some(sub) if rows > self.keep => self.forget(sub)?,
                _ => return Ok(()),
            }
        }
    }

    fn ask(&mut self, sub: i64, query: Query, answered: bool) -> Result<()> {
        if !answered {
            self.pin(sub, &query)?;
        }
        let mut have = Vec::new();
        if query.limit.is_some() {
            let mut ids = self
                .db
                .prepare_cached("SELECT id FROM member WHERE sub=?")?;
            let rows = ids.query_map([sub], |r| r.get(0))?;
            have = rows.collect::<rusqlite::Result<_>>()?;
        }
        let since = if answered || !have.is_empty() {
            self.version()?
        } else {
            0
        };
        self.send(&Up::Subscribe {
            sub: self.wire(sub)?,
            query,
            since,
            have,
            ranges: None,
        });
        Ok(())
    }

    /// Offer rows we already have from other results, so that scrolling back does
    /// not download them again. Pinning keeps them until Machine answers.
    fn pin(&self, sub: i64, query: &Query) -> Result<()> {
        if !self.tables.contains_key(&query.table) {
            return Ok(());
        }
        let old = members(&self.db, sub)?;
        self.db.execute("DELETE FROM member WHERE sub=?", [sub])?;
        self.pin_fresh(sub, query)?;
        for id in old {
            drop_unused(&self.db, &query.table, &id)?;
        }
        Ok(())
    }

    fn pin_fresh(&self, sub: i64, query: &Query) -> Result<()> {
        if query.limit.is_none() {
            return Ok(());
        }
        let Ok(rows) = select(&self.db, &self.tables, query) else {
            return Ok(());
        };
        for row in rows {
            let id = row["id"].as_str().unwrap_or("");
            if self.fresh(&query.table, id)? {
                self.db
                    .prepare_cached("INSERT OR IGNORE INTO member VALUES(?,?)")?
                    .execute(params![sub, id])?;
            }
        }
        Ok(())
    }

    /// Rows are up to date only while an answered and open query includes them.
    fn fresh(&self, table: &str, id: &str) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached("SELECT 1 FROM member m JOIN sub s ON s.id=m.sub WHERE m.id=? AND s.tab=? AND s.answered=1 AND s.open=1 AND s.at IS NULL")?
            .exists([id, table])?)
    }

    fn unsubscribe(&mut self, query: &Query) -> Result<()> {
        let text = serde_json::to_string(query)?;
        let Some(sub) = self.find(&text, false)? else {
            return Ok(());
        };
        let wire = self.wire(sub)?;
        self.forget(sub)?;
        self.send(&Up::Unsubscribe { sub: wire });
        Ok(())
    }

    fn forget(&mut self, sub: i64) -> Result<()> {
        let table: String = self
            .db
            .query_row("SELECT tab FROM sub WHERE id=?", [sub], |r| r.get(0))?;
        let tx = self.db.unchecked_transaction()?;
        let ids = members(&tx, sub)?;
        tx.execute("DELETE FROM sub WHERE id=?", [sub])?;
        tx.execute("DELETE FROM member WHERE sub=?", [sub])?;
        if self.tables.contains_key(&table) {
            for id in ids {
                drop_unused(&tx, &table, &id)?;
            }
        }
        tx.commit()?;
        self.live.remove(&sub);
        Ok(())
    }

    /// Rows, membership and confirmed commands change together. No reader can see
    /// a command disappear before its rows arrive.
    fn apply(&mut self, batch: Batch) -> Result<()> {
        let mut adopted = false;
        let tx = self.db.unchecked_transaction()?;
        if let Some(epoch) = &batch.epoch {
            let known: Option<String> = meta(&tx, "epoch")?;
            if known.as_ref() != Some(epoch) {
                tx.execute_batch("DELETE FROM member; DELETE FROM sub WHERE open=0; UPDATE sub SET answered=0,ranges='[]',at=NULL;")?;
                for table in self.tables.keys() {
                    tx.execute(&format!("DELETE FROM {}", sql_name(table)), [])?;
                }
                set_meta(&tx, "epoch", epoch)?;
                adopted = true;
            }
        }
        for table in batch.tables {
            table::define(&tx, &mut self.tables, table)?;
        }
        let mut loose = BTreeSet::new();
        for (name, rows) in &batch.rows {
            let table = self.tables.get(name).context("Rows before their table")?;
            for row in rows {
                table.put(&tx, row, 0, 0)?;
                loose.insert((name.clone(), row[0].as_str().unwrap_or("").to_owned()));
            }
        }
        for (wire, delta) in &batch.subs {
            let known: Option<(i64, String)> = tx
                .prepare_cached("SELECT id,tab FROM sub WHERE wire=? AND open=1")?
                .query_row([wire], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            // The user may have left while the answer was on its way.
            let Some((sub, table)) = known else { continue };
            let sub = &sub;
            if let Some(error) = &delta.error {
                tx.execute("UPDATE sub SET error=? WHERE id=?", params![error, sub])?;
                continue;
            }
            if delta.reset {
                loose.extend(
                    members(&tx, *sub)?
                        .into_iter()
                        .map(|id| (table.clone(), id)),
                );
                tx.execute("DELETE FROM member WHERE sub=?", [sub])?;
            }
            for id in &delta.gone {
                tx.prepare_cached("DELETE FROM member WHERE sub=? AND id=?")?
                    .execute(params![sub, id])?;
                loose.insert((table.clone(), id.clone()));
            }
            for id in &delta.add {
                tx.prepare_cached("INSERT OR IGNORE INTO member VALUES(?,?)")?
                    .execute(params![sub, id])?;
            }
            tx.prepare_cached(
                "UPDATE sub SET answered=1,at=NULL WHERE id=? AND (answered=0 OR at IS NOT NULL)",
            )?
            .execute([sub])?;
            if let Some(ranges) = &delta.ranges {
                tx.prepare_cached("UPDATE sub SET ranges=? WHERE id=?")?
                    .execute(params![serde_json::to_string(ranges)?, sub])?;
            }
            if let Some(done) = delta.page {
                self.pages.retain(|(n, s, _)| s != sub || *n > done);
            }
            self.live.insert(*sub);
        }
        for (table, id) in loose {
            drop_unused(&tx, &table, &id)?;
        }
        tx.execute("DELETE FROM outbox WHERE seq<=?", [batch.done])?;
        for (seq, error) in &batch.failed {
            tx.execute(
                "INSERT OR IGNORE INTO failed VALUES(?,?)",
                params![seq, error],
            )?;
        }
        set_meta(&tx, "version", batch.version)?;
        tx.commit()?;
        if adopted {
            self.send(&Up::Adopted);
        }
        Ok(())
    }

    fn read(&self, query: &Query) -> Result<Answer> {
        let sub: Option<(i64, bool, Option<String>)> = self
            .db
            .prepare_cached("SELECT id,answered,error FROM sub WHERE query=? AND (feed>0)=0")?
            .query_row([serde_json::to_string(query)?], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        if let Some((_, _, Some(error))) = &sub {
            anyhow::bail!("{error}");
        }
        let answered = sub.as_ref().filter(|s| s.1).map(|s| s.0);
        let state = match answered {
            None => State::Partial,
            Some(id) if self.live.contains(&id) => State::Live,
            Some(_) => State::Cached,
        };
        if !self.tables.contains_key(&query.table) {
            return Ok(Answer {
                rows: Vec::new(),
                state: State::Partial,
                exact: false,
            });
        }
        // Dropping the transaction rolls the preview back.
        let tx = self.db.unchecked_transaction()?;
        let exact = self.preview(&tx)?;
        let limit = query.limit;
        let mut rows = match answered {
            None => select(&tx, &self.tables, query)?,
            Some(sub) => {
                // Stale rows can wait for another query's answer. Leave them out.
                let mut wide = query.clone();
                wide.limit = None;
                let mut rows = Vec::new();
                for row in select(&tx, &self.tables, &wide)? {
                    if limit.is_some_and(|n| rows.len() == n as usize) {
                        break;
                    }
                    if self.shows(&tx, sub, &query.table, row["id"].as_str().unwrap_or(""))? {
                        rows.push(row);
                    }
                }
                rows
            }
        };
        if let Some(limit) = limit {
            rows.truncate(limit as usize);
        }
        Ok(Answer { rows, state, exact })
    }

    fn read_feed(&self, query: &Query) -> Result<Feed> {
        let query = plain(query);
        let mut out = Feed {
            pieces: Vec::new(),
            state: State::Partial,
            exact: false,
            version: None,
        };
        let sub = self.find(&serde_json::to_string(&query)?, true)?;
        let Some(sub) = sub.filter(|_| self.tables.contains_key(&query.table)) else {
            return Ok(out);
        };
        type Row = (bool, Option<String>, String, bool);
        let (answered, error, ranges, moving): Row = self.db.query_row(
            "SELECT answered,error,ranges,open=1 AND at IS NULL FROM sub WHERE id=?",
            [sub],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        if let Some(error) = error {
            anyhow::bail!("{error}");
        }
        let mut ranges: Vec<Range> = serde_json::from_str(&ranges)?;
        if answered {
            out.state = if self.live.contains(&sub) {
                State::Live
            } else {
                State::Cached
            };
            out.version = moving.then(|| self.version()).transpose()?;
        } else {
            // Nothing is known yet, except what the user has just written here.
            let lo = Some((json!(UNSENT), String::new()));
            ranges = vec![Range { lo, hi: None }];
        }
        let tx = self.db.unchecked_transaction()?;
        out.exact = self.preview(&tx)? && answered;
        for range in ranges {
            let part = feed::within(&query, std::slice::from_ref(&range))?;
            let mut rows = Vec::new();
            for row in select(&tx, &self.tables, &part)? {
                if self.shows(&tx, sub, &query.table, row["id"].as_str().unwrap_or(""))? {
                    rows.push(row);
                }
            }
            out.pieces.push(Piece { range, rows });
        }
        Ok(out)
    }

    fn shows(&self, db: &Connection, sub: i64, table: &str, id: &str) -> Result<bool> {
        if db
            .prepare_cached("SELECT 1 FROM member WHERE sub=? AND id=?")?
            .exists(params![sub, id])?
        {
            return Ok(true);
        }
        // Not in Machine's answer, so a preview must have put it here.
        let touched = db
            .prepare_cached(&format!(
                "SELECT 1 FROM {} WHERE id=? AND _v>0",
                sql_name(table)
            ))?
            .exists([id])?;
        let held = db
            .prepare_cached(
                "SELECT 1 FROM member m JOIN sub s ON s.id=m.sub WHERE m.id=? AND s.tab=?",
            )?
            .exists([id, table])?;
        Ok(touched && (!held || self.fresh(table, id)?))
    }

    /// Run unsent commands over the rows. Returns false if one of them could have
    /// given another result with rows that only Machine has.
    fn preview(&self, db: &Connection) -> Result<bool> {
        let mut exact = true;
        for call in self.pending()? {
            let Some(action) = self
                .tables
                .get(&call.table)
                .and_then(|t| t.actions.get(&call.action))
            else {
                exact = false;
                continue;
            };
            if action.ops.is_none() {
                exact = false;
                continue;
            }
            db.execute_batch("SAVEPOINT call")?;
            let position = UNSENT + call.seq;
            let result = action.resolve(&call.args, position).and_then(|ops| {
                ops.iter()
                    .try_for_each(|op| op.apply(db, &self.tables, position))?;
                Ok(ops)
            });
            match result {
                Ok(ops) => {
                    for op in ops.iter().filter(|o| matches!(o, Op::UpdateWhere { .. })) {
                        exact &= self.whole(op.table())?;
                    }
                }
                // Machine may know better. Show the rows without this command.
                Err(_) => {
                    db.execute_batch("ROLLBACK TO call")?;
                    exact = false;
                }
            }
            db.execute_batch("RELEASE call")?;
        }
        Ok(exact)
    }

    fn whole(&self, table: &str) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached("SELECT 1 FROM sub WHERE query=? AND (feed>0)=0 AND answered=1")?
            .exists([serde_json::to_string(&Query::table(table))?])?)
    }
}

/// A feed is the same feed whatever its page size.
fn plain(query: &Query) -> Query {
    let mut query = query.clone();
    query.limit = None;
    query
}

fn key(query: &Query, row: &Object) -> Result<Key> {
    let value = row[feed::column(query)?].clone();
    Ok((value, row["id"].as_str().unwrap_or("").into()))
}

fn members(db: &Connection, sub: i64) -> Result<Vec<String>> {
    let mut query = db.prepare_cached("SELECT id FROM member WHERE sub=?")?;
    let rows = query.query_map([sub], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn drop_unused(db: &Connection, table: &str, id: &str) -> Result<()> {
    let used = db
        .prepare_cached("SELECT 1 FROM member m JOIN sub s ON s.id=m.sub WHERE m.id=? AND s.tab=?")?
        .exists([id, table])?;
    if !used {
        db.prepare_cached(&format!("DELETE FROM {} WHERE id=?", sql_name(table)))?
            .execute([id])?;
    }
    Ok(())
}

//! Machine owns the data. It runs commands, numbers every change and tells each
//! connection how its queries differ from what that Remote already has.
use crate::feed::{self, Page, Range};
use crate::query::{Compiled, Query};
use crate::table::{self, Object, Op, Table, Tables, meta, set_meta, sql_name, version_index};
use crate::wire::{Batch, Delta, Up, line};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Write as _};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

type Handler = Box<dyn Fn(&Write<'_>, &Object) -> Result<()> + Send>;

/// The open transaction, as Machine's own code sees it.
pub struct Write<'a> {
    db: &'a Connection,
    tables: &'a Tables,
    version: i64,
}

impl Write<'_> {
    pub fn apply(&self, op: Op) -> Result<()> {
        op.apply(self.db, self.tables, self.version)
    }
    pub fn read(&self, query: &Query) -> Result<Vec<Object>> {
        select(self.db, self.tables, query)
    }
}

struct Sub {
    query: Query,
    /// What this Remote has, once the first answer has been worked out.
    held: Option<HashSet<String>>,
    since: i64,
    fresh: bool,
    feed: Option<Loaded>,
}

/// What a Remote holds of a feed and what it asked for next.
struct Loaded {
    ranges: Vec<Range>,
    pages: Vec<(i64, Page)>,
}

struct Conn {
    remote: String,
    subs: BTreeMap<i64, Sub>,
    errors: BTreeMap<i64, String>,
    announced: HashSet<String>,
    ready: bool,
    greeted: bool,
    /// The Remote's copy came from another database.
    foreign: bool,
    done: i64,
    tick: u64,
}

struct Inner {
    db: Connection,
    tables: Tables,
    handlers: HashMap<(String, String), Handler>,
    epoch: String,
    version: i64,
    floor: i64,
    conns: HashMap<u64, Conn>,
    streams: HashMap<u64, UnixStream>,
    sockets: Vec<PathBuf>,
    next: u64,
    /// Moves on every event a connection may have to report.
    tick: u64,
    stopped: bool,
    skip_unaffected: bool,
}

#[derive(Clone)]
pub struct Machine(Arc<(Mutex<Inner>, Condvar)>);

impl Machine {
    pub fn open(path: &Path) -> Result<Self> {
        let db = table::open(path)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS remotes (id TEXT PRIMARY KEY, seq INTEGER NOT NULL) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS failures (remote TEXT, seq INTEGER, error TEXT NOT NULL, PRIMARY KEY(remote,seq)) WITHOUT ROWID;",
        )?;
        let epoch = match meta(&db, "epoch")? {
            Some(epoch) => epoch,
            None => {
                let epoch = format!("{:016x}", fastrand::u64(..));
                set_meta(&db, "epoch", &epoch)?;
                epoch
            }
        };
        let inner = Inner {
            tables: table::load(&db)?,
            handlers: HashMap::new(),
            epoch,
            version: meta(&db, "version")?.unwrap_or(0),
            floor: meta(&db, "floor")?.unwrap_or(0),
            conns: HashMap::new(),
            streams: HashMap::new(),
            sockets: Vec::new(),
            next: 0,
            tick: 0,
            stopped: false,
            skip_unaffected: true,
            db,
        };
        Ok(Self(Arc::new((Mutex::new(inner), Condvar::new()))))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.0.lock().unwrap()
    }

    pub fn define(&self, table: Table) -> Result<()> {
        let inner = &mut *self.lock();
        table::define(&inner.db, &mut inner.tables, table)
    }

    /// Code for an action whose result a Remote cannot work out.
    pub fn handle(
        &self,
        table: &str,
        action: &str,
        run: impl Fn(&Write<'_>, &Object) -> Result<()> + Send + 'static,
    ) {
        let key = (table.into(), action.into());
        self.lock().handlers.insert(key, Box::new(run));
    }

    /// Change data from Machine's side, as an agent or a schedule would.
    pub fn write<T>(&self, run: impl FnOnce(&Write<'_>) -> Result<T>) -> Result<T> {
        let inner = &mut *self.lock();
        let version = inner.version + 1;
        let tx = inner.db.unchecked_transaction()?;
        let out = run(&Write {
            db: &tx,
            tables: &inner.tables,
            version,
        })?;
        set_meta(&tx, "version", version)?;
        tx.commit()?;
        inner.version = version;
        inner.tick += 1;
        self.0.1.notify_all();
        Ok(out)
    }

    pub fn read(&self, query: &Query) -> Result<Vec<Object>> {
        let inner = self.lock();
        select(&inner.db, &inner.tables, query)
    }

    pub fn version(&self) -> i64 {
        self.lock().version
    }

    pub fn skip_unaffected(&self, on: bool) {
        self.lock().skip_unaffected = on;
    }

    /// Forget deletions. A Remote that is further behind gets a full answer.
    pub fn forget_deletions(&self) -> Result<()> {
        let inner = &mut *self.lock();
        inner.db.execute("DELETE FROM tomb", [])?;
        set_meta(&inner.db, "floor", inner.version)?;
        inner.floor = inner.version;
        Ok(())
    }

    pub fn listen(&self, path: &Path) -> Result<()> {
        let listener = UnixListener::bind(path)?;
        self.lock().sockets.push(path.to_owned());
        let machine = self.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if machine.lock().stopped {
                    break;
                }
                machine.accept(stream);
            }
        });
        Ok(())
    }

    /// Drop every connection. The database stays.
    pub fn stop(&self) {
        let inner = &mut *self.lock();
        inner.stopped = true;
        inner.conns.clear();
        for (_, stream) in inner.streams.drain() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        self.0.1.notify_all();
        for path in inner.sockets.drain(..) {
            // Wake the listener so that it notices.
            let _ = UnixStream::connect(path);
        }
    }

    pub fn accept(&self, stream: UnixStream) {
        let Ok(reader) = stream.try_clone() else {
            return;
        };
        let Ok(control) = stream.try_clone() else {
            return;
        };
        let id = {
            let inner = &mut *self.lock();
            inner.next += 1;
            inner.streams.insert(inner.next, control);
            inner.next
        };
        let machine = self.clone();
        std::thread::spawn(move || {
            // Any broken or invalid line ends the connection. The Remote comes back.
            let _ = machine.listen_to(id, reader);
            let inner = &mut *machine.lock();
            inner.conns.remove(&id);
            if let Some(stream) = inner.streams.remove(&id) {
                let _ = stream.shutdown(Shutdown::Both);
            }
            machine.0.1.notify_all();
        });
        let machine = self.clone();
        std::thread::spawn(move || {
            let _ = machine.report_to(id, stream);
        });
    }

    fn listen_to(&self, id: u64, stream: UnixStream) -> Result<()> {
        let mut reader = BufReader::new(stream);
        let mut text = Vec::new();
        loop {
            text.clear();
            if reader.read_until(b'\n', &mut text)? == 0 || text.last() != Some(&b'\n') {
                return Ok(());
            }
            let up: Up = serde_json::from_slice(&text)?;
            let inner = &mut *self.lock();
            ensure!(!inner.stopped, "Machine stopped");
            inner.receive(id, up)?;
            inner.tick += 1;
            self.0.1.notify_all();
        }
    }

    /// One thread per connection. While it writes, later changes pile up in the
    /// database and become a single batch, so a slow Remote needs no queue.
    fn report_to(&self, id: u64, mut stream: UnixStream) -> Result<()> {
        loop {
            let batch = {
                let mut guard = self.lock();
                loop {
                    let inner = &mut *guard;
                    match inner.conns.get(&id) {
                        Some(conn) if conn.ready && conn.tick != inner.tick => break,
                        None if !inner.streams.contains_key(&id) => return Ok(()),
                        _ => guard = self.0.1.wait(guard).unwrap(),
                    }
                }
                guard.batch(id)?
            };
            if let Some(batch) = batch {
                stream.write_all(&line(&batch))?;
            }
        }
    }
}

impl Inner {
    fn receive(&mut self, id: u64, up: Up) -> Result<()> {
        if let Up::Hello {
            remote,
            epoch,
            oldest,
        } = up
        {
            self.forget_failures(&remote, oldest)?;
            let conn = Conn {
                remote,
                subs: BTreeMap::new(),
                errors: BTreeMap::new(),
                announced: HashSet::new(),
                ready: false,
                greeted: false,
                foreign: epoch.as_ref() != Some(&self.epoch),
                done: -1,
                tick: 0,
            };
            self.conns.insert(id, conn);
            return Ok(());
        }
        let conn = self.conns.get_mut(&id).context("Say hello first")?;
        match up {
            Up::Hello { .. } => unreachable!("Handled above"),
            Up::Subscribe {
                sub,
                query,
                since,
                have,
                ranges,
            } => {
                let checked = match &ranges {
                    Some(ranges) => {
                        feed::within(&query, ranges).and_then(|q| q.compile(&self.tables))
                    }
                    None => query.compile(&self.tables),
                };
                if let Err(error) = checked {
                    conn.errors.insert(sub, error.to_string());
                    return Ok(());
                }
                let since = if conn.foreign || since > self.version {
                    0
                } else {
                    since
                };
                let sub_state = Sub {
                    held: (since > 0 && query.limit.is_some() && ranges.is_none())
                        .then(|| have.into_iter().collect()),
                    query,
                    since,
                    fresh: true,
                    feed: ranges.map(|ranges| Loaded {
                        ranges,
                        pages: Vec::new(),
                    }),
                };
                conn.subs.insert(sub, sub_state);
            }
            Up::Page { sub, number, page } => {
                if let Some(feed) = conn.subs.get_mut(&sub).and_then(|s| s.feed.as_mut()) {
                    feed.pages.push((number, page));
                }
            }
            Up::Adopted => conn.foreign = false,
            Up::Ready => conn.ready = true,
            Up::Unsubscribe { sub } => {
                conn.subs.remove(&sub);
            }
            Up::Call {
                seq,
                oldest,
                table,
                action,
                args,
            } => {
                let remote = conn.remote.clone();
                self.forget_failures(&remote, oldest)?;
                self.call(&remote, seq, &table, &action, &args)?;
            }
        }
        Ok(())
    }

    fn forget_failures(&self, remote: &str, oldest: i64) -> Result<()> {
        self.db
            .prepare_cached("DELETE FROM failures WHERE remote=? AND seq<?")?
            .execute(params![remote, oldest])?;
        Ok(())
    }

    fn last_call(&self, remote: &str) -> Result<Option<i64>> {
        Ok(self
            .db
            .prepare_cached("SELECT seq FROM remotes WHERE id=?")?
            .query_row([remote], |r| r.get(0))
            .optional()?)
    }

    /// The change and the mark that it ran are one transaction. Commands from a
    /// Remote come in order, so one number per Remote is enough to skip repeats.
    fn call(
        &mut self,
        remote: &str,
        seq: i64,
        table: &str,
        name: &str,
        args: &Object,
    ) -> Result<()> {
        if let Some(last) = self.last_call(remote)? {
            if seq <= last {
                return Ok(());
            }
            ensure!(seq == last + 1, "Command {} is missing", last + 1);
        }
        let version = self.version + 1;
        let tx = self.db.unchecked_transaction()?;
        tx.execute_batch("SAVEPOINT call")?;
        let write = Write {
            db: &tx,
            tables: &self.tables,
            version,
        };
        let run = || -> Result<()> {
            let action = self
                .tables
                .get(table)
                .and_then(|t| t.actions.get(name))
                .with_context(|| format!("No action '{table}.{name}'"))?;
            action.check(args)?;
            if action.ops.is_some() {
                for op in action.resolve(args, version)? {
                    write.apply(op)?;
                }
                return Ok(());
            }
            match self.handlers.get(&(table.into(), name.into())) {
                Some(handler) => handler(&write, args),
                None => bail!("Action '{table}.{name}' has no code"),
            }
        };
        if let Err(error) = run() {
            tx.execute_batch("ROLLBACK TO call")?;
            tx.execute(
                "INSERT OR REPLACE INTO failures VALUES(?,?,?)",
                params![remote, seq, error.to_string()],
            )?;
        }
        tx.execute_batch("RELEASE call")?;
        set_meta(&tx, "version", version)?;
        tx.prepare_cached("INSERT OR REPLACE INTO remotes VALUES(?,?)")?
            .execute(params![remote, seq])?;
        tx.commit()?;
        self.version = version;
        Ok(())
    }

    fn batch(&mut self, id: u64) -> Result<Option<Batch>> {
        let done = {
            let remote = &self.conns.get(&id).context("Gone")?.remote;
            self.last_call(remote)?.unwrap_or(0)
        };
        let conn = self.conns.get_mut(&id).context("Gone")?;
        conn.tick = self.tick;
        let mut batch = Batch {
            version: self.version,
            done,
            ..Batch::default()
        };
        let mut rows = BTreeMap::<String, HashMap<String, Vec<Value>>>::new();
        for (sub, error) in std::mem::take(&mut conn.errors) {
            let error = Some(error);
            batch.subs.insert(
                sub,
                Delta {
                    error,
                    ..Delta::default()
                },
            );
        }
        for (id, sub) in &mut conn.subs {
            let asked = sub.feed.as_ref().is_some_and(|f| !f.pages.is_empty());
            if !sub.fresh && sub.since == self.version && !asked {
                continue;
            }
            let look = Look {
                db: &self.db,
                table: &self.tables[&sub.query.table],
                query: sub.query.compile(&self.tables)?,
                floor: self.floor,
                skip: self.skip_unaffected,
                few: !sub.fresh,
            };
            let (found, delta) = if sub.feed.is_some() {
                look.feed(&self.tables, sub)?
            } else {
                look.difference(sub)?
            };
            if sub.fresh && conn.announced.insert(sub.query.table.clone()) {
                batch.tables.push(look.table.clone());
            }
            // A full answer can be empty, and that is news too.
            let news = delta.reset
                || delta.ranges.is_some()
                || !found.is_empty()
                || !delta.add.is_empty()
                || !delta.gone.is_empty();
            if news || sub.fresh {
                batch.subs.insert(*id, delta);
            }
            if !found.is_empty() {
                let into = rows.entry(sub.query.table.clone()).or_default();
                into.extend(found);
            }
            sub.since = self.version;
            sub.fresh = false;
        }
        for (table, found) in rows {
            batch.rows.insert(table, found.into_values().collect());
        }
        if !conn.greeted {
            batch.epoch = Some(self.epoch.clone());
        } else if batch.subs.is_empty() && conn.done == done {
            return Ok(None);
        }
        if conn.done != done {
            let mut query = self
                .db
                .prepare_cached("SELECT seq,error FROM failures WHERE remote=?")?;
            batch.failed = query
                .query_map([&conn.remote], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
        }
        conn.greeted = true;
        conn.done = done;
        Ok(Some(batch))
    }
}

struct Look<'a> {
    db: &'a Connection,
    table: &'a Table,
    query: Compiled,
    floor: i64,
    skip: bool,
    /// Few rows changed, so start from those and not from the condition.
    few: bool,
}

type Found = HashMap<String, Vec<Value>>;

impl Look<'_> {
    fn difference(&self, sub: &mut Sub) -> Result<(Found, Delta)> {
        if sub.query.limit.is_some() {
            self.limited(sub)
        } else {
            self.whole(sub)
        }
    }

    /// `since` goes last, after the parameters of the condition.
    fn params(&self, since: Option<i64>) -> Vec<Sql> {
        let mut list = self.query.params.clone();
        list.extend(since.map(Sql::Integer));
        list
    }

    fn all(&self, since: Option<i64>) -> Result<Vec<Vec<Value>>> {
        let extra = since.map_or("", |_| "AND _v>?");
        let from = match since {
            Some(_) => self.changed(),
            None => sql_name(&self.table.name),
        };
        let sql = format!(
            "SELECT {} FROM {from} WHERE ({}) {extra} {} {}",
            self.table.select(),
            self.query.filter,
            self.query.order,
            self.query.limit
        );
        let mut query = self.db.prepare_cached(&sql)?;
        let rows = query.query_map(params_from_iter(self.params(since)), |r| self.table.read(r))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn changed(&self) -> String {
        let name = sql_name(&self.table.name);
        if self.few {
            format!("{name} INDEXED BY {}", version_index(&self.table.name))
        } else {
            name
        }
    }

    fn ids(&self, sql: &str, since: Option<i64>) -> Result<HashSet<String>> {
        let mut query = self.db.prepare_cached(sql)?;
        let rows = query.query_map(params_from_iter(self.params(since)), |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// A row made after `since` was never there, so it does not count.
    fn deleted(&self, since: i64) -> Result<Vec<String>> {
        let mut query = self
            .db
            .prepare_cached("SELECT id FROM tomb WHERE tab=?1 AND v>?2 AND c<=?2")?;
        let rows = query.query_map(params![self.table.name, since], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Without a limit a row's place depends on that row alone, so it is enough
    /// to look at the rows that changed.
    fn whole(&self, sub: &mut Sub) -> Result<(Found, Delta)> {
        let name = sql_name(&self.table.name);
        let mut delta = Delta::default();
        if sub.since < self.floor.max(1) {
            let found: Found = self.all(None)?.into_iter().map(keyed).collect();
            delta.reset = true;
            delta.add = found.keys().cloned().collect();
            sub.held = Some(found.keys().cloned().collect());
            return Ok((found, delta));
        }
        let since = sub.since;
        let found: Found = self.all(Some(since))?.into_iter().map(keyed).collect();
        let mut gone = self.deleted(since)?;
        let at = self.query.params.len() + 1;
        let left = format!(
            "SELECT id FROM {} WHERE ({}) IS NOT TRUE AND _v>?{at} AND _c<=?{at}",
            self.changed(),
            self.query.filter
        );
        gone.extend(self.ids(&left, Some(since))?);
        match &mut sub.held {
            Some(held) => {
                delta.add = found
                    .keys()
                    .filter(|id| held.insert((*id).clone()))
                    .cloned()
                    .collect();
                gone.retain(|id| held.remove(id));
            }
            // After a reconnect the Remote ignores IDs it does not hold.
            None => {
                delta.add = found.keys().cloned().collect();
                let all = format!("SELECT id FROM {name} WHERE {}", self.query.filter);
                sub.held = Some(self.ids(&all, None)?);
            }
        }
        delta.gone = gone;
        Ok((found, delta))
    }

    /// First bring the stretches the Remote holds up to date, then add pages. All
    /// of it is read at one version, so stretches can be joined safely.
    fn feed(&self, tables: &Tables, sub: &mut Sub) -> Result<(Found, Delta)> {
        let mut state = sub.feed.take().context("Not a feed")?;
        let look = |query: &Query| -> Result<Look<'_>> {
            Ok(Look {
                db: self.db,
                table: self.table,
                query: query.compile(tables)?,
                floor: self.floor,
                skip: self.skip,
                few: self.few,
            })
        };
        let mut pages = std::mem::take(&mut state.pages);
        // Too far behind to say what was deleted. Start over with the newest rows.
        let lost = sub.since < self.floor.max(1);
        let (mut found, mut delta) = if lost {
            state.ranges.clear();
            sub.held = Some(HashSet::new());
            let reset = true;
            (
                Found::new(),
                Delta {
                    reset,
                    ..Delta::default()
                },
            )
        } else {
            look(&feed::within(&sub.query, &state.ranges)?)?.whole(sub)?
        };
        // The newest rows come first. If they do not reach what the Remote already
        // has, a hole stays between them and nothing else is downloaded.
        if lost || sub.fresh {
            let limit = sub.query.limit.unwrap_or(50);
            let newest = Page {
                from: None,
                older: true,
                limit,
            };
            pages.insert(0, (0, newest));
        }
        let column = feed::column(&sub.query)?;
        let at = self.table.columns.iter().position(|c| c.name == column);
        let at = at.context("No such column")? + 1;
        let held = sub.held.get_or_insert_default();
        for (number, page) in pages {
            let rows = look(&page.query(&sub.query)?)?.all(None)?;
            let count = rows.len();
            let mut last = None;
            for row in rows {
                let place = row[at].clone();
                let (id, row) = keyed(row);
                last = Some((place, id.clone()));
                if held.insert(id.clone()) {
                    delta.add.push(id.clone());
                    found.insert(id, row);
                }
            }
            feed::add(&mut state.ranges, page.range(count, last)?);
            delta.ranges = Some(state.ranges.clone());
            delta.page = Some(number);
        }
        sub.feed = Some(state);
        Ok((found, delta))
    }

    /// With a limit one row can push out another, so the query runs again.
    fn limited(&self, sub: &mut Sub) -> Result<(Found, Delta)> {
        let held = sub.held.take().unwrap_or_default();
        if self.skip && !sub.fresh && !self.affects(&held, sub.since)? {
            sub.held = Some(held);
            return Ok(Default::default());
        }
        let changed = format!(
            "SELECT id FROM {} WHERE ({}) AND _v>?",
            sql_name(&self.table.name),
            self.query.filter
        );
        let changed = self.ids(&changed, Some(sub.since))?;
        let mut found = Found::new();
        let mut now = HashSet::new();
        let mut delta = Delta {
            reset: sub.since == 0,
            ..Delta::default()
        };
        for row in self.all(None)? {
            let (id, row) = keyed(row);
            let new = !held.contains(&id);
            if new {
                delta.add.push(id.clone());
            }
            if new || changed.contains(&id) {
                found.insert(id.clone(), row);
            }
            now.insert(id);
        }
        delta.gone = held.difference(&now).cloned().collect();
        sub.held = Some(now);
        Ok((found, delta))
    }

    fn affects(&self, held: &HashSet<String>, since: i64) -> Result<bool> {
        if since < self.floor || self.deleted(since)?.iter().any(|id| held.contains(id)) {
            return Ok(true);
        }
        let sql = format!(
            "SELECT id, ({}) IS TRUE FROM {} WHERE _v>?",
            self.query.filter,
            sql_name(&self.table.name)
        );
        let mut query = self.db.prepare_cached(&sql)?;
        let mut rows = query.query(params_from_iter(self.params(Some(since))))?;
        while let Some(row) = rows.next()? {
            if row.get::<_, bool>(1)? || held.contains(row.get_ref(0)?.as_str()?) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn keyed(row: Vec<Value>) -> (String, Vec<Value>) {
    (row[0].as_str().unwrap_or("").to_owned(), row)
}

pub(crate) fn select(db: &Connection, tables: &Tables, query: &Query) -> Result<Vec<Object>> {
    let compiled = query.compile(tables)?;
    let look = Look {
        db,
        table: &tables[&query.table],
        query: compiled,
        floor: 0,
        skip: false,
        few: false,
    };
    let rows = look.all(None)?;
    Ok(rows.into_iter().map(|r| look.table.object(r)).collect())
}

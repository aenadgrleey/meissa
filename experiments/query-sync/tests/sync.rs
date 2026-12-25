mod common;
use common::Cutter;
use query_sync_spike::demo::{self, dialogs, insert, messages, open_tasks};
use query_sync_spike::table::Object;
use query_sync_spike::{Expr, Feed, Key, Machine, Op, Query, Remote, State};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct Rig {
    dir: tempfile::TempDir,
    machine: Machine,
    socket: PathBuf,
    starts: usize,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let machine = Machine::open(&dir.path().join("machine.db")).unwrap();
        demo::install(&machine).unwrap();
        let socket = dir.path().join("m0");
        machine.listen(&socket).unwrap();
        Self {
            dir,
            machine,
            socket,
            starts: 0,
        }
    }
    /// Record every version of every message, to compare a Remote that is behind.
    fn record(&self) {
        let db = self.open_db();
        db.execute_batch(
            "CREATE TABLE past(n INTEGER PRIMARY KEY, v INTEGER, id TEXT, dialog TEXT, position INTEGER, text TEXT);
             CREATE INDEX past_id ON past(id, n);
             INSERT INTO past(v,id,dialog,position,text) SELECT _v,id,dialog,position,text FROM t_messages;
             CREATE TRIGGER p1 AFTER INSERT ON t_messages BEGIN INSERT INTO past(v,id,dialog,position,text) VALUES(new._v,new.id,new.dialog,new.position,new.text); END;
             CREATE TRIGGER p2 AFTER UPDATE ON t_messages BEGIN INSERT INTO past(v,id,dialog,position,text) VALUES(new._v,new.id,new.dialog,new.position,new.text); END;
             CREATE TRIGGER p3 AFTER INSERT ON tomb WHEN new.tab='messages' BEGIN INSERT INTO past(v,id) VALUES(new.v,new.id); END;",
        )
        .unwrap();
    }
    fn open_db(&self) -> Connection {
        let db = Connection::open(self.dir.path().join("machine.db")).unwrap();
        db.busy_timeout(Duration::from_secs(5)).unwrap();
        db
    }
    fn restart(&mut self) {
        self.machine.stop();
        self.starts += 1;
        self.machine = Machine::open(&self.dir.path().join("machine.db")).unwrap();
        demo::install(&self.machine).unwrap();
        self.socket = self.dir.path().join(format!("m{}", self.starts));
        self.machine.listen(&self.socket).unwrap();
    }
    fn remote(&self, name: &str) -> Remote {
        Remote::open(&self.dir.path().join(name)).unwrap()
    }
    fn seed(&self) {
        self.machine
            .write(|w| {
                for b in ["food", "home", "tap0", "tap1"] {
                    w.apply(insert(
                        "budgets",
                        json!({"id":b,"name":b,"spent":0,"taps":0}),
                    ))?;
                }
                for p in 0..3 {
                    w.apply(insert(
                        "projects",
                        json!({"id":format!("p{p}"),"name":"P","open":true}),
                    ))?;
                    for t in 0..5 {
                        w.apply(insert("tasks", json!({"id":format!("p{p}t{t}"),"project":format!("p{p}"),"title":"T","done":false})))?;
                    }
                }
                for d in 0..3 {
                    w.apply(insert(
                        "dialogs",
                        json!({"id":format!("d{d}"),"title":"D","active":d}),
                    ))?;
                    for m in 0..40 {
                        w.apply(insert("messages", json!({"id":format!("d{d}m{m}"),"dialog":format!("d{d}"),"author":"agent","text":format!("text {m}"),"status":"done","position":m-100})))?;
                    }
                }
                Ok(())
            })
            .unwrap();
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.machine.stop();
    }
}

fn whole(table: &str) -> Query {
    Query::table(table)
}

fn ids(rows: &[Object]) -> Vec<&str> {
    rows.iter().map(|r| r["id"].as_str().unwrap()).collect()
}

fn ready(rig: &Rig, name: &str, queries: &[Query]) -> Remote {
    let remote = rig.remote(name);
    for q in queries {
        remote.subscribe(q).unwrap();
    }
    remote.connect(&rig.socket).unwrap();
    for q in queries {
        remote.wait_live(q).unwrap();
    }
    remote
}

fn eventually(what: &str, check: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(Instant::now() < end, "Never happened: {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_command_changes_query_results_offline_and_survives_a_restart() {
    let rig = Rig::new();
    rig.seed();
    let remote = ready(&rig, "r", &[open_tasks(), dialogs(), messages("d0", 10)]);
    remote.disconnect();
    remote
        .call("tasks", "finish", json!({"id":"p0t0"}))
        .unwrap();
    remote
        .call(
            "messages",
            "send",
            json!({"id":"new","dialog":"d0","text":"hi"}),
        )
        .unwrap();
    drop(remote);

    let remote = rig.remote("r");
    let tasks = remote.read(&open_tasks()).unwrap();
    assert_eq!((tasks.rows.len(), tasks.state), (14, State::Cached));
    let list = remote.read(&messages("d0", 10)).unwrap();
    assert_eq!((list.rows.len(), ids(&list.rows)[0]), (10, "new"));
    // The same command moved the dialog to the top of another list.
    assert_eq!(ids(&remote.read(&dialogs()).unwrap().rows)[0], "d0");
    assert_eq!(rig.machine.read(&open_tasks()).unwrap().len(), 15);

    remote.connect(&rig.socket).unwrap();
    remote.settle().unwrap();
    assert_eq!(rig.machine.read(&open_tasks()).unwrap().len(), 14);
    let list = remote.read(&messages("d0", 10)).unwrap();
    assert_eq!(list.rows, rig.machine.read(&messages("d0", 10)).unwrap());
}

#[test]
fn a_bulk_command_is_exact_only_with_the_whole_table() {
    let rig = Rig::new();
    rig.seed();
    let full = ready(&rig, "full", &[whole("projects"), whole("tasks")]);
    let part = open_tasks().limit(3);
    let some = ready(&rig, "some", &[whole("projects"), part.clone()]);
    for remote in [&full, &some] {
        remote.disconnect();
        remote
            .call("projects", "close", json!({"id":"p0"}))
            .unwrap();
    }
    let answer = full.read(&open_tasks()).unwrap();
    assert_eq!((answer.rows.len(), answer.exact), (10, true));
    let answer = some.read(&part).unwrap();
    // Three better rows exist on Machine. The Remote says it cannot know them.
    assert_eq!((answer.rows.len(), answer.exact), (0, false));
}

#[test]
fn a_refused_command_disappears_with_a_reason() {
    let rig = Rig::new();
    rig.seed();
    let queries = [whole("expenses"), whole("budgets")];
    let a = ready(&rig, "a", &queries);
    let b = ready(&rig, "b", &queries);
    let add = json!({"id":"e","budget":"food","amount":7});
    let seq = a.call("expenses", "add", add).unwrap();
    a.wait_confirmed(seq).unwrap();
    eventually("b sees the expense", || {
        b.read(&queries[0]).unwrap().rows.len() == 1
    });
    a.disconnect();
    b.disconnect();
    // Both move the same expense offline. The second one would count it twice.
    a.call(
        "expenses",
        "move",
        json!({"id":"e","from":"food","to":"home","amount":7}),
    )
    .unwrap();
    let late = b
        .call(
            "expenses",
            "move",
            json!({"id":"e","from":"food","to":"tap0","amount":7}),
        )
        .unwrap();
    a.connect(&rig.socket).unwrap();
    a.settle().unwrap();
    b.connect(&rig.socket).unwrap();
    b.settle().unwrap();
    assert!(b.failures().unwrap()[&late].contains("has changed"));
    let budgets = b.read(&queries[1]).unwrap().rows;
    let spent = |id: &str| budgets.iter().find(|r| r["id"] == id).unwrap()["spent"].clone();
    assert_eq!(
        (spent("food"), spent("home"), spent("tap0")),
        (json!(0), json!(7), json!(0))
    );
}

#[test]
fn machine_code_is_waited_for_and_a_bad_query_is_refused() {
    let rig = Rig::new();
    rig.seed();
    let remote = ready(&rig, "r", &[whole("tasks")]);
    remote.disconnect();
    remote
        .call("tasks", "finish", json!({"id":"p0t0"}))
        .unwrap();
    remote.call("tasks", "tidy", json!({})).unwrap();
    let answer = remote.read(&whole("tasks")).unwrap();
    assert_eq!((answer.rows.len(), answer.exact), (15, false));
    remote.connect(&rig.socket).unwrap();
    remote.settle().unwrap();
    assert_eq!(remote.read(&whole("tasks")).unwrap().rows.len(), 14);

    let bad = whole("tasks").filter(Expr::Eq("dnoe".into(), true.into()));
    remote.subscribe(&bad).unwrap();
    eventually("refusal", || {
        remote
            .read(&bad)
            .is_err_and(|e| e.to_string().contains("No column"))
    });
    assert!(remote.connected());
    assert!(remote.call("tasks", "finish", json!({"id":5})).is_err());
}

#[test]
fn scrolling_back_downloads_only_older_rows() {
    let rig = Rig::new();
    rig.seed();
    let remote = ready(&rig, "r", &[messages("d0", 10)]);
    let (first, _) = remote.traffic();
    remote.subscribe(&messages("d0", 20)).unwrap();
    // Until Machine answers, the ten known rows are there and marked partial.
    assert!(remote.read(&messages("d0", 20)).unwrap().rows.len() >= 10);
    remote.wait_live(&messages("d0", 20)).unwrap();
    remote.unsubscribe(&messages("d0", 10)).unwrap();
    let (more, _) = remote.traffic();
    // Ten more rows cost no more than the first ten did.
    assert!(more <= first, "{more} > {first}");
    let rows = remote.read(&messages("d0", 20)).unwrap().rows;
    assert_eq!(rows, rig.machine.read(&messages("d0", 20)).unwrap());
    remote.unsubscribe(&messages("d0", 20)).unwrap();
    assert_eq!(remote.stored_rows("messages").unwrap(), 0);
}

#[test]
fn a_full_answer_can_be_empty() {
    let rig = Rig::new();
    let one = || insert("tasks", json!({"id":"t","done":false}));
    rig.machine.write(|w| w.apply(one())).unwrap();
    let remote = ready(&rig, "r", &[whole("tasks")]);
    remote.disconnect();
    let (table, id) = ("tasks".to_owned(), "t".into());
    rig.machine
        .write(|w| w.apply(Op::Delete { table, id }))
        .unwrap();
    rig.machine.forget_deletions().unwrap();
    remote.connect(&rig.socket).unwrap();
    remote.wait_live(&whole("tasks")).unwrap();
    assert!(remote.read(&whole("tasks")).unwrap().rows.is_empty());
}

#[test]
fn a_slow_connection_hears_that_everything_is_gone() {
    let rig = Rig::new();
    let stream = UnixStream::connect(&rig.socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut slow = Script(BufReader::new(stream));
    slow.send(json!({"hello":{"remote":"slow","epoch":null,"oldest":1}}));
    slow.send(json!({"subscribe":{"sub":1,"query":{"table":"tasks"},"since":0}}));
    slow.send(json!("ready"));
    // Too much for the socket buffer, so Machine waits in the middle of a line.
    let title = "x".repeat(4_000_000);
    rig.machine
        .write(|w| w.apply(insert("tasks", json!({"id":"t","title":title}))))
        .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let (table, id) = ("tasks".to_owned(), "t".into());
    rig.machine
        .write(|w| w.apply(Op::Delete { table, id }))
        .unwrap();
    rig.machine.forget_deletions().unwrap();
    assert_eq!(slow.until("rows")["tasks"][0][0], "t");
    assert_eq!(slow.until("subs")["1"], json!({"reset":true}));
}

#[test]
fn a_new_machine_database_replaces_the_copy() {
    let rig = Rig::new();
    rig.seed();
    let queries = [whole("tasks"), messages("d0", 10)];
    let remote = ready(&rig, "r", &queries);
    let other = Rig::new();
    other
        .machine
        .write(|w| w.apply(insert("tasks", json!({"id":"only","done":false}))))
        .unwrap();
    remote.connect(&other.socket).unwrap();
    eventually("the other data", || {
        ids(&remote.read(&queries[0]).unwrap().rows) == ["only"]
            && remote.read(&queries[1]).unwrap().rows.is_empty()
    });
    assert_eq!(remote.stored_rows("messages").unwrap(), 0);
}

/// Machine's side of a conversation, one line at a time.
struct Script(BufReader<UnixStream>);

impl Script {
    fn accept(listener: &UnixListener) -> Self {
        Self(BufReader::new(listener.accept().unwrap().0))
    }
    fn send(&mut self, batch: Value) {
        writeln!(self.0.get_mut(), "{batch}").unwrap();
    }
    fn until(&mut self, kind: &str) -> Value {
        loop {
            let mut line = String::new();
            assert!(self.0.read_line(&mut line).unwrap() > 0);
            let up: Value = serde_json::from_str(&line).unwrap();
            if up == kind || up.get(kind).is_some() {
                return up[kind].clone();
            }
        }
    }
}

#[test]
fn a_row_kept_for_an_unanswered_query_is_neither_shown_nor_offered_when_stale() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fake");
    let listener = UnixListener::bind(&path).unwrap();
    let remote = Remote::open(&dir.path().join("r")).unwrap();
    let all = whole("tasks").limit(10);
    remote.subscribe(&open_tasks()).unwrap();
    remote.connect(&path).unwrap();
    let mut machine = Script::accept(&listener);
    machine.until("ready");
    machine.send(json!({"epoch":"e","version":1,"done":0,
        "tables":[{"name":"tasks","columns":[{"name":"done","kind":"bool"}]}],
        "rows":{"tasks":[["a",false],["b",false]]},"subs":{"1":{"add":["a","b"]}}}));
    remote.wait_live(&open_tasks()).unwrap();
    remote.subscribe(&all).unwrap();
    assert_eq!(machine.until("subscribe")["have"], json!(["a", "b"]));
    // Someone finished "a" before Machine read the new query.
    machine.send(json!({"version":2,"done":0,"subs":{"1":{"gone":["a"]}}}));
    eventually("a is gone", || {
        ids(&remote.read(&open_tasks()).unwrap().rows) == ["b"]
    });
    drop(machine);
    eventually("the cut", || !remote.connected());
    remote.connect(&path).unwrap();
    let mut machine = Script::accept(&listener);
    machine.until("subscribe");
    assert_eq!(machine.until("subscribe")["have"], json!(["b"]));
}

fn feed(dialog: &str) -> Query {
    messages(dialog, 5)
}

fn place(row: &Object) -> Key {
    (row["position"].clone(), row["id"].as_str().unwrap().into())
}

fn sizes(feed: &Feed) -> Vec<usize> {
    feed.pieces.iter().map(|p| p.rows.len()).collect()
}

fn burst(rig: &Rig, from: i64, count: i64) {
    rig.machine
        .write(|w| {
            (from..from + count).try_for_each(|n| {
                w.apply(insert("messages", json!({"id":format!("b{n}"),"dialog":"d0","author":"agent","text":"new","position":n / 3})))
            })
        })
        .unwrap();
}

/// All that a feed shows, checked against Machine: right rows, no silent gap.
fn check_feed(rig: &Rig, feed: &Feed, dialog: &str) {
    let all = rig.machine.read(&messages(dialog, 100_000)).unwrap();
    let mut at = 0;
    for piece in &feed.pieces {
        let Some(first) = piece.rows.first() else {
            continue;
        };
        at += all[at..].iter().position(|r| r == first).unwrap();
        assert_eq!(piece.rows, all[at..at + piece.rows.len()]);
        at += piece.rows.len();
    }
}

#[test]
fn a_closed_feed_opens_offline_and_marks_what_it_missed() {
    let rig = Rig::new();
    rig.seed();
    let remote = rig.remote("r");
    let d0 = feed("d0");
    remote.open_feed(&d0).unwrap();
    remote.connect(&rig.socket).unwrap();
    remote.settle().unwrap();
    let shown = remote.read_feed(&d0).unwrap();
    assert_eq!((sizes(&shown), shown.state), (vec![5], State::Live));
    // Nothing changed, so opening it again downloads no rows.
    let (first, _) = remote.traffic();
    remote.close_feed(&d0).unwrap();
    remote.open_feed(&d0).unwrap();
    remote.settle().unwrap();
    let (again, _) = remote.traffic();
    assert!(again < first / 4, "{again} of {first}");
    let lo = shown.pieces[0].range.lo.clone().unwrap();
    remote.load(&d0, &lo, true, 5).unwrap();
    remote.settle().unwrap();
    remote.close_feed(&d0).unwrap();
    remote.disconnect();

    // Offline and after a restart, everything that was read is still there.
    drop(remote);
    let remote = rig.remote("r");
    let shown = remote.read_feed(&d0).unwrap();
    assert_eq!((sizes(&shown), shown.state), (vec![10], State::Cached));

    // Meanwhile 30 messages come, one old one is edited and one is deleted.
    burst(&rig, 0, 30);
    let old = |n: usize| shown.pieces[0].rows[n]["id"].clone();
    let Value::Object(set) = json!({"text":"edited"}) else {
        unreachable!()
    };
    rig.machine
        .write(|w| {
            w.apply(Op::Update {
                table: "messages".into(),
                id: old(1),
                set,
            })?;
            w.apply(Op::Delete {
                table: "messages".into(),
                id: old(2),
            })
        })
        .unwrap();
    remote.open_feed(&d0).unwrap();
    remote.connect(&rig.socket).unwrap();
    remote.settle().unwrap();
    let shown = remote.read_feed(&d0).unwrap();
    assert_eq!(
        sizes(&shown),
        [5, 9],
        "25 messages are missing and it shows"
    );
    assert_eq!(shown.pieces[1].rows[1]["text"], "edited");
    check_feed(&rig, &shown, "d0");

    // Fill the hole from both sides until the stretches meet.
    let mut pages = 0;
    loop {
        let shown = remote.read_feed(&d0).unwrap();
        let [new, old] = &shown.pieces[..] else { break };
        let from = if pages % 2 == 0 {
            &new.range.lo
        } else {
            &old.range.hi
        };
        remote
            .load(&d0, from.as_ref().unwrap(), pages % 2 == 0, 5)
            .unwrap();
        remote.settle().unwrap();
        pages += 1;
        assert!(pages < 10);
    }
    let shown = remote.read_feed(&d0).unwrap();
    assert_eq!(sizes(&shown), [39]);
    check_feed(&rig, &shown, "d0");
}

#[test]
fn catching_up_does_not_list_rows_of_others() {
    let rig = Rig::new();
    rig.seed();
    let remote = ready(&rig, "r", &[open_tasks()]);
    remote.disconnect();
    let task = |id: &str| (String::from("tasks"), Value::from(id));
    rig.machine
        .write(|w| {
            for n in 0..300 {
                w.apply(insert("tasks", json!({"id":format!("x{n}"),"done":true})))?;
            }
            // The Remote holds the first of these. It must hear that it is gone.
            let (table, id) = task("p0t0");
            w.apply(Op::Delete { table, id })?;
            w.apply(insert("tasks", json!({"id":"p0t0","done":true})))?;
            let (table, id) = task("x0");
            w.apply(Op::Delete { table, id })
        })
        .unwrap();
    remote.traffic();
    remote.connect(&rig.socket).unwrap();
    remote.wait_live(&open_tasks()).unwrap();
    assert!(remote.traffic().0 < 1500);
    let rows = remote.read(&open_tasks()).unwrap().rows;
    assert_eq!(rows, rig.machine.read(&open_tasks()).unwrap());
}

#[test]
fn rows_of_a_closed_feed_are_not_offered_as_current() {
    let rig = Rig::new();
    rig.seed();
    let remote = ready(&rig, "r", &[whole("tasks")]);
    let d0 = feed("d0");
    remote.open_feed(&d0).unwrap();
    remote.settle().unwrap();
    remote.close_feed(&d0).unwrap();
    // An edit the closed feed does not hear about, then a change that moves the
    // Remote past it.
    let Value::Object(set) = json!({"text":"edited"}) else {
        unreachable!()
    };
    let (table, id) = ("messages".to_owned(), "d0m39".into());
    rig.machine
        .write(|w| w.apply(Op::Update { table, id, set }))
        .unwrap();
    rig.machine
        .write(|w| w.apply(insert("tasks", json!({"id":"later","done":false}))))
        .unwrap();
    remote.wait_version(rig.machine.version()).unwrap();
    let list = messages("d0", 10);
    remote.subscribe(&list).unwrap();
    remote.wait_live(&list).unwrap();
    let rows = remote.read(&list).unwrap().rows;
    assert_eq!(rows, rig.machine.read(&list).unwrap());
}

#[test]
fn a_jump_to_an_old_message_does_not_join_the_newest_ones() {
    let rig = Rig::new();
    rig.seed();
    let remote = rig.remote("r");
    let d0 = feed("d0");
    remote.open_feed(&d0).unwrap();
    remote.connect(&rig.socket).unwrap();
    remote.settle().unwrap();
    let found = (json!(-90), "d0m10".to_owned());
    remote.load(&d0, &found, true, 3).unwrap();
    remote.load(&d0, &found, false, 3).unwrap();
    remote.settle().unwrap();
    let shown = remote.read_feed(&d0).unwrap();
    assert_eq!(sizes(&shown), [5, 7]);
    // An old message in the island is still followed.
    let Value::Object(set) = json!({"text":"edited"}) else {
        unreachable!()
    };
    rig.machine
        .write(|w| {
            w.apply(Op::Update {
                table: "messages".into(),
                id: "d0m9".into(),
                set,
            })
        })
        .unwrap();
    remote.wait_version(rig.machine.version()).unwrap();
    check_feed(&rig, &remote.read_feed(&d0).unwrap(), "d0");
    // The beginning of the dialog is known to be the beginning.
    let lo = remote.read_feed(&d0).unwrap().pieces[1]
        .range
        .lo
        .clone()
        .unwrap();
    remote.load(&d0, &lo, true, 50).unwrap();
    remote.settle().unwrap();
    assert_eq!(remote.read_feed(&d0).unwrap().pieces[1].range.lo, None);
}

#[test]
fn a_late_answer_to_an_earlier_opening_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fake");
    let listener = UnixListener::bind(&path).unwrap();
    let remote = Remote::open(&dir.path().join("r")).unwrap();
    let d0 = feed("d0");
    remote.open_feed(&d0).unwrap();
    remote.connect(&path).unwrap();
    let mut machine = Script::accept(&listener);
    let first = machine.until("subscribe")["sub"].clone();
    machine.until("ready");
    let whole = json!([{"lo":null,"hi":null}]);
    machine.send(json!({"epoch":"e","version":1,"done":0,
        "tables":[{"name":"messages","columns":[{"name":"dialog","kind":"text"},{"name":"position","kind":"int"}]}],
        "rows":{"messages":[["a","d0",1]]},"subs":{first.to_string():{"add":["a"],"ranges":whole}}}));
    remote.settle().unwrap();
    remote.close_feed(&d0).unwrap();
    // This one says "b" is new. The closed feed must not hear it.
    machine.send(json!({"version":2,"done":0,
        "rows":{"messages":[["b","d0",2]]},"subs":{first.to_string():{"add":["b"]}}}));
    remote.wait_version(2).unwrap();
    remote.open_feed(&d0).unwrap();
    machine.send(json!({"version":3,"done":0,
        "rows":{"messages":[["c","d0",3]]},"subs":{first.to_string():{"add":["c"]}}}));
    remote.wait_version(3).unwrap();
    drop(machine);
    eventually("the cut", || !remote.connected());
    remote.connect(&path).unwrap();
    let mut machine = Script::accept(&listener);
    // It still needs everything after version 1, "b" included.
    let again = machine.until("subscribe");
    assert_eq!((&again["since"], again["sub"] == first), (&json!(1), false));
}

/// What a Remote shows must be exactly what Machine had at that version, even
/// when the Remote is offline.
fn check_past(past: &Connection, remote: &Remote, dialog: &str) {
    let feed = remote.read_feed(&feed(dialog)).unwrap();
    let Some(version) = feed.version else { return };
    let mut query = past
        .prepare_cached(
            "SELECT id,position,text FROM past p WHERE dialog=?1 AND v<=?2
             AND n=(SELECT max(n) FROM past WHERE id=p.id AND v<=?2)",
        )
        .unwrap();
    let mut truth: Vec<(i64, String, String)> = query
        .query_map(rusqlite::params![dialog, version], |r| {
            Ok((r.get(1)?, r.get(0)?, r.get(2)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    truth.sort();
    truth.reverse();
    let mut below: Option<Key> = None;
    for (n, piece) in feed.pieces.iter().enumerate() {
        let number = |k: &Key| (k.0.as_i64().unwrap(), k.1.clone());
        let (lo, hi) = (
            piece.range.lo.as_ref().map(number),
            piece.range.hi.as_ref().map(number),
        );
        assert_eq!(hi.is_none(), n == 0, "Only the newest stretch is open");
        if let Some(below) = &below {
            assert!(number(below) > *hi.as_ref().unwrap(), "Stretches overlap");
        }
        below = piece.range.lo.clone();
        let want: Vec<_> = truth
            .iter()
            .filter(|(p, id, _)| {
                let key = (*p, id.clone());
                lo.as_ref().is_none_or(|lo| key >= *lo) && hi.as_ref().is_none_or(|hi| key <= *hi)
            })
            .cloned()
            .collect();
        let have: Vec<_> = piece
            .rows
            .iter()
            .map(|r| {
                let (position, id) = number(&place(r));
                (position, id, r["text"].as_str().unwrap().to_owned())
            })
            // The user's own unsent messages.
            .filter(|r| r.0 < 1 << 52)
            .collect();
        assert_eq!(have, want, "version {version}, {:?}", piece.range);
    }
}

/// Open, close, scroll, fill holes and jump, as a restless user would.
fn browse(remote: &Remote, rng: &mut fastrand::Rng) {
    let query = feed(&format!("d{}", rng.u32(..3)));
    match rng.u32(..8) {
        0 | 1 => remote.open_feed(&query).unwrap(),
        2 => remote.close_feed(&query).unwrap(),
        3 if rng.u32(..4) == 0 => {
            remote.keep_closed(rng.i64(..20)).unwrap();
            remote.keep_closed(50_000).unwrap();
        }
        4 => {
            // A place that may not exist, as a stale search result.
            let place = (json!(rng.i64(-110..200)), String::new());
            let _ = remote.load(&query, &place, rng.bool(), rng.u32(1..6));
        }
        _ => {
            let pieces = remote.read_feed(&query).unwrap().pieces;
            if pieces.is_empty() {
                return;
            }
            let range = &pieces[rng.usize(..pieces.len())].range;
            let older = rng.bool();
            if let Some(from) = if older { &range.lo } else { &range.hi } {
                // Fails only if the feed was forgotten in between.
                let _ = remote.load(&query, from, older, rng.u32(1..8));
            }
        }
    }
}

/// What must hold on every Remote at every moment, connected or not.
fn check_related(remote: &Remote, taps: &(String, i64)) {
    let queries = [
        whole("budgets"),
        whole("expenses"),
        whole("projects"),
        whole("tasks"),
        open_tasks(),
    ];
    let answers = remote.read_all(&queries).unwrap();
    if answers.iter().any(|a| a.state == State::Partial) {
        return;
    }
    let [budgets, expenses, projects, tasks, open] = &answers[..] else {
        unreachable!()
    };
    for budget in &budgets.rows {
        let mine = expenses.rows.iter().filter(|e| e["budget"] == budget["id"]);
        let sum: i64 = mine.map(|e| e["amount"].as_i64().unwrap()).sum();
        assert_eq!(budget["spent"], sum, "{budget:?}");
        if budget["id"] == taps.0.as_str() {
            assert_eq!(
                budget["taps"], taps.1,
                "A tap was lost, repeated or flickered"
            );
        }
    }
    let unfinished: Vec<_> = tasks.rows.iter().filter(|t| t["done"] == false).collect();
    assert_eq!(unfinished, open.rows.iter().collect::<Vec<_>>());
    for project in projects.rows.iter().filter(|p| p["open"] == false) {
        assert!(!unfinished.iter().any(|t| t["project"] == project["id"]));
    }
}

fn act(remote: &Remote, rng: &mut fastrand::Rng, taps: &mut (String, i64), n: usize) {
    let id = || Value::from(format!("{}-{n}", taps.0));
    let pick = |q: Query, rng: &mut fastrand::Rng| {
        let rows = remote.read(&q).unwrap().rows;
        (!rows.is_empty()).then(|| rows[rng.usize(..rows.len())].clone())
    };
    let budget = |rng: &mut fastrand::Rng| if rng.bool() { "food" } else { "home" };
    let result = match rng.u32(..9) {
        0 | 1 => {
            let done = remote.call("budgets", "tap", json!({"id":taps.0}));
            taps.1 += i64::from(done.is_ok());
            done
        }
        2 | 3 => remote.call(
            "expenses",
            "add",
            json!({"id":id(),"budget":budget(rng),"amount":rng.i64(1..50)}),
        ),
        4 => match pick(whole("expenses"), rng) {
            Some(e) => remote.call(
                "expenses",
                "move",
                json!({"id":e["id"],"from":e["budget"],"to":budget(rng),"amount":e["amount"]}),
            ),
            None => return,
        },
        5 => remote.call(
            "tasks",
            "add",
            json!({"id":id(),"project":format!("p{}", rng.u32(..3)),"title":"new"}),
        ),
        6 => match pick(open_tasks(), rng) {
            Some(t) => remote.call("tasks", "finish", json!({"id":t["id"]})),
            None => return,
        },
        7 if rng.u32(..12) == 0 => remote.call(
            "projects",
            "close",
            json!({"id":format!("p{}", rng.u32(..3))}),
        ),
        7 if rng.u32(..6) == 0 => remote.call("tasks", "tidy", json!({})),
        _ => remote.call(
            "messages",
            "send",
            json!({"id":id(),"dialog":format!("d{}", rng.u32(..3)),"text":"hello"}),
        ),
    };
    // Before the first answer the Remote does not know the actions yet.
    if let Err(error) = result {
        assert!(error.to_string().starts_with("No action"), "{error}");
    }
}

/// An agent works on Machine meanwhile.
fn agent(rig: &Rig, rng: &mut fastrand::Rng, step: usize) {
    let dialog = format!("d{}", rng.u32(..3));
    let old = rig.machine.read(&messages(&dialog, 50)).unwrap();
    let table = "messages".to_owned();
    let op = match rng.u32(..3) {
        0 => insert(
            "messages",
            json!({"id":format!("a{step}"),"dialog":dialog,"author":"agent","text":"answer","position":step}),
        ),
        _ if old.is_empty() => return,
        1 => Op::Delete {
            table,
            id: old[rng.usize(..old.len())]["id"].clone(),
        },
        // An old message returns to the end, so it can leave one
        // limited result and enter another.
        _ => {
            let id = old[rng.usize(..old.len())]["id"].clone();
            let position = step as i64 * if rng.bool() { 1 } else { -1 };
            let Value::Object(set) = json!({"position":position,"text":format!("edit {step}")})
            else {
                unreachable!()
            };
            Op::Update { table, id, set }
        }
    };
    rig.machine.write(|w| w.apply(op)).unwrap();
}

fn story(seed: u64) {
    let mut rng = fastrand::Rng::with_seed(seed);
    let mut rig = Rig::new();
    rig.seed();
    rig.record();
    let past = rig.open_db();
    let always = [
        whole("budgets"),
        whole("expenses"),
        whole("projects"),
        whole("tasks"),
        open_tasks(),
        dialogs(),
    ];
    let cutters: Vec<_> = (0..2)
        .map(|n| {
            Cutter::new(
                rig.dir.path().join(format!("c{n}")),
                &rig.socket,
                seed * 2 + n,
            )
        })
        .collect();
    let mut remotes: Vec<_> = (0..2).map(|n| rig.remote(&format!("r{n}"))).collect();
    let mut taps: Vec<_> = (0..2).map(|n| (format!("tap{n}"), 0)).collect();
    let mut scrolled = [Vec::new(), Vec::new()];
    for remote in &remotes {
        always.iter().for_each(|q| remote.subscribe(q).unwrap());
    }
    for step in 0..200 {
        let n = rng.usize(..2);
        match rng.u32(..20) {
            0..=9 => act(&remotes[n], &mut rng, &mut taps[n], step),
            10..=12 => {
                let query = messages(&format!("d{}", rng.u32(..3)), rng.u32(1..5) * 10);
                remotes[n].subscribe(&query).unwrap();
                scrolled[n].push(query);
            }
            13 if !scrolled[n].is_empty() => {
                let at = rng.usize(..scrolled[n].len());
                let query = scrolled[n].swap_remove(at);
                scrolled[n].retain(|q| *q != query);
                remotes[n].unsubscribe(&query).unwrap();
            }
            14 | 15 => {
                agent(&rig, &mut rng, step);
            }
            16 => remotes[n].disconnect(),
            17 if rng.bool() => {
                remotes[n].disconnect();
                remotes[n] = rig.remote(&format!("r{n}"));
            }
            18 if rng.u32(..4) == 0 => {
                rig.restart();
                cutters.iter().for_each(|c| c.aim(&rig.socket));
            }
            19 if rng.bool() => rig.machine.forget_deletions().unwrap(),
            _ => std::thread::sleep(Duration::from_micros(rng.u64(..800))),
        }
        browse(&remotes[n], &mut rng);
        if rng.u32(..12) == 0 {
            burst(&rig, step as i64 * 20 + 1000, rng.i64(3..15));
        }
        for (n, remote) in remotes.iter().enumerate() {
            if !remote.connected() && rng.u32(..4) == 0 {
                assert_eq!(remote.error(), None);
                remote.connect(&cutters[n].path).unwrap();
            }
            check_related(remote, &taps[n]);
            let dialog = format!("d{}", rng.u32(..3));
            check_past(&past, remote, &dialog);
        }
    }
    cutters.iter().for_each(Cutter::calm);
    for (n, remote) in remotes.iter().enumerate() {
        remote.disconnect();
        remote.connect(&cutters[n].path).unwrap();
    }
    remotes.iter().for_each(|r| r.settle().unwrap());
    // Compare once after reconnecting and again after changes on a live
    // connection. Reconnecting would hide a change that was not reported.
    compare(&rig, &remotes, &always, &scrolled, &taps, seed);
    for step in 200..220 {
        agent(&rig, &mut rng, step);
        if rng.bool() {
            rig.machine.forget_deletions().unwrap();
        }
        act(&remotes[step % 2], &mut rng, &mut taps[step % 2], step);
        if step % 5 == 0 {
            remotes.iter().for_each(|r| r.settle().unwrap());
            compare(&rig, &remotes, &always, &scrolled, &taps, seed);
        }
        browse(&remotes[step % 2], &mut rng);
    }
    for (n, remote) in remotes.iter().enumerate() {
        for d in ["d0", "d1", "d2"] {
            remote.open_feed(&feed(d)).unwrap();
        }
        remote.settle().unwrap();
        for d in ["d0", "d1", "d2"] {
            check_past(&past, remote, d);
            eventually(&format!("seed {seed}, remote {n}, feed {d}"), || {
                let shown = remote.read_feed(&feed(d)).unwrap();
                let newest = rig.machine.read(&feed(d)).unwrap();
                // Deletions can leave the loaded stretch shorter than a page.
                let rows = &shown.pieces[0].rows;
                let same = rows.len().min(newest.len());
                shown.state == State::Live && rows[..same] == newest[..same]
            });
            check_feed(&rig, &remote.read_feed(&feed(d)).unwrap(), d);
            remote.close_feed(&feed(d)).unwrap();
        }
        remote.keep_closed(0).unwrap();
    }
    compare(&rig, &remotes, &always, &scrolled, &taps, seed);
}

fn compare(
    rig: &Rig,
    remotes: &[Remote],
    always: &[Query],
    scrolled: &[Vec<Query>; 2],
    taps: &[(String, i64)],
    seed: u64,
) {
    for (n, remote) in remotes.iter().enumerate() {
        for query in always.iter().chain(&scrolled[n]) {
            eventually(&format!("seed {seed}, remote {n}, {query:?}"), || {
                let answer = remote.read(query).unwrap();
                answer.state == State::Live && answer.rows == rig.machine.read(query).unwrap()
            });
        }
        check_related(remote, &taps[n]);
        // No row outlives the queries that asked for it.
        let mut wanted: Vec<String> = Vec::new();
        for query in &scrolled[n] {
            wanted.extend(
                ids(&rig.machine.read(query).unwrap())
                    .iter()
                    .map(|s| s.to_string()),
            );
        }
        wanted.sort();
        wanted.dedup();
        let db = Connection::open(rig.dir.path().join(format!("r{n}"))).unwrap();
        let count = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap() as usize;
        let lost = "SELECT count(*) FROM t_messages WHERE id NOT IN (SELECT id FROM member)";
        assert_eq!(count(lost), 0);
        if count("SELECT count(*) FROM sub WHERE feed>0") == 0 {
            assert_eq!(count("SELECT count(*) FROM t_messages"), wanted.len());
        }
    }
}

#[test]
fn random_cuts_restarts_and_offline_work_end_in_the_same_data() {
    // `SEEDS=7..8` repeats one story.
    let range = std::env::var("SEEDS").unwrap_or("0..40".into());
    let (from, to) = range.split_once("..").unwrap();
    for seed in from.parse().unwrap()..to.parse().unwrap() {
        story(seed);
    }
}

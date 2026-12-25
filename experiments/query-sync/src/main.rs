//! Traffic and cost. Correctness lives in the tests.
use anyhow::Result;
use query_sync_spike::demo::{self, dialogs, insert, messages, open_tasks};
use query_sync_spike::{Machine, Op, Query, Remote};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

const TEXT: &str = "A message of ordinary length, two or three lines on a phone. It says what was done, what is left and asks one question at the end. ";

fn message(dialog: usize, n: i64, text: &str) -> Op {
    let id = format!("{:08x}-{dialog:04}-{n:010}", dialog * 7919);
    insert(
        "messages",
        json!({"id":id,"dialog":format!("d{dialog}"),"author":"agent","text":text,"status":"done","position":n}),
    )
}

fn kb(bytes: u64) -> String {
    format!("{:.1} KB", bytes as f64 / 1000.0)
}

fn median(mut list: Vec<Duration>) -> String {
    list.sort();
    let at = |q: usize| list[(list.len() - 1) * q / 100].as_secs_f64() * 1000.0;
    format!("{:.2} / {:.2} ms", at(50), at(95))
}

fn step(name: &str, remote: &Remote) {
    // The other thread counts a batch before it wakes anyone.
    let (down, up) = remote.traffic();
    println!("| {name} | {} | {} |", kb(down), kb(up));
}

fn traffic(dir: &Path) -> Result<()> {
    let machine = Machine::open(&dir.join("m1.db"))?;
    demo::install(&machine)?;
    let socket = dir.join("s1");
    machine.listen(&socket)?;
    machine.write(|w| {
        for d in 0..200 {
            w.apply(insert("dialogs", json!({"id":format!("d{d}"),"title":format!("Dialog number {d}"),"last":&TEXT[..80],"active":d})))?;
            for m in 0..100 {
                w.apply(message(d, m, &TEXT.repeat(2)))?;
            }
        }
        w.apply(insert("budgets", json!({"id":"food","name":"Food","spent":0,"taps":0})))?;
        for e in 0..10_000 {
            w.apply(insert("expenses", json!({"id":format!("expense-{e:08}"),"budget":"food","amount":0,"note":&TEXT[..60]})))?;
        }
        Ok(())
    })?;
    let remote = Remote::open(&dir.join("r1.db"))?;
    let (list, open) = (dialogs(), messages("d199", 50));
    println!("\n| Step | Down | Up |\n| --- | --- | --- |");
    remote.subscribe(&list)?;
    remote.subscribe(&open)?;
    remote.connect(&socket)?;
    remote.settle()?;
    step("Open the app: 50 of 200 dialogs, 50 messages", &remote);
    remote.subscribe(&messages("d199", 100))?;
    remote.settle()?;
    remote.unsubscribe(&open)?;
    step("Scroll back 50 more", &remote);
    let sees = |id: &str| -> Result<()> {
        while !remote
            .read(&messages("d199", 100))?
            .rows
            .iter()
            .any(|r| r["id"] == id)
        {
            std::thread::sleep(Duration::from_micros(200));
        }
        Ok(())
    };
    machine.write(|w| {
        w.apply(insert("messages", json!({"id":"fresh","dialog":"d199","author":"agent","text":TEXT.repeat(2),"position":1000})))
    })?;
    sees("fresh")?;
    step("Receive one message", &remote);
    machine.write(|w| w.apply(message(5, 1000, TEXT)))?;
    std::thread::sleep(Duration::from_millis(50));
    step("Someone writes in a dialog that is not open", &remote);
    let seq = remote.call(
        "messages",
        "send",
        json!({"id":"mine","dialog":"d199","text":"Yes, go on"}),
    )?;
    remote.wait_confirmed(seq)?;
    step("Send a short message", &remote);
    remote.disconnect();
    remote.connect(&socket)?;
    remote.wait_live(&messages("d199", 100))?;
    step("Reconnect, nothing changed", &remote);
    remote.disconnect();
    for n in 0..10 {
        machine.write(|w| w.apply(message(199, 2000 + n, &TEXT.repeat(2))))?;
    }
    remote.connect(&socket)?;
    remote.wait_live(&messages("d199", 100))?;
    step("Reconnect after 10 new messages", &remote);

    remote.subscribe(&Query::table("expenses"))?;
    remote.subscribe(&Query::table("budgets"))?;
    remote.settle()?;
    step("Install a mini-app with 10,000 rows", &remote);
    remote.disconnect();
    remote.connect(&socket)?;
    remote.wait_live(&Query::table("expenses"))?;
    step("Reconnect with that app, nothing changed", &remote);

    let answer = TEXT.repeat(16);
    machine.write(|w| {
        w.apply(insert(
            "messages",
            json!({"id":"live","dialog":"d199","author":"agent","text":"","position":5000}),
        ))
    })?;
    sees("live")?;
    remote.traffic();
    let pieces = 200;
    for n in 1..=pieces {
        let text = &answer[..answer.len() * n / pieces];
        let Value::Object(set) = json!({ "text": text }) else {
            unreachable!()
        };
        machine.write(|w| {
            w.apply(Op::Update {
                table: "messages".into(),
                id: "live".into(),
                set,
            })
        })?;
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(50));
    let name = format!(
        "A {} answer that grows in {pieces} pieces",
        kb(answer.len() as u64)
    );
    step(&name, &remote);
    machine.stop();
    Ok(())
}

fn fanout(dir: &Path) -> Result<()> {
    println!(
        "\n100,000 messages in 1,000 dialogs. Time from a write to its arrival, median / p95.\n"
    );
    println!("| Open queries | Skip the untouched | Run all again |\n| --- | --- | --- |");
    let machine = Machine::open(&dir.join("m2.db"))?;
    demo::install(&machine)?;
    let socket = dir.join("s2");
    machine.listen(&socket)?;
    machine.write(|w| (0..100_000).try_for_each(|n| w.apply(message(n % 1000, n as i64, TEXT))))?;
    let mut next = 1_000_000;
    for count in [1, 10, 100, 1000] {
        let remote = Remote::open(&dir.join(format!("f{count}.db")))?;
        for d in 0..count {
            remote.subscribe(&messages(&format!("d{d}"), 50))?;
        }
        remote.connect(&socket)?;
        remote.settle()?;
        let mut cells = Vec::new();
        for skip in [true, false] {
            machine.skip_unaffected(skip);
            let mut times = Vec::new();
            for _ in 0..100 {
                next += 1;
                let target = machine.version() + 1;
                let start = Instant::now();
                machine.write(|w| w.apply(message(0, next, TEXT)))?;
                remote.wait_version(target)?;
                times.push(start.elapsed());
            }
            cells.push(median(times));
        }
        println!("| {count} | {} | {} |", cells[0], cells[1]);
        remote.disconnect();
    }
    machine.stop();
    Ok(())
}

fn preview(dir: &Path) -> Result<()> {
    println!("\nReading on the Remote with unsent commands, median / p95.\n");
    println!("| Unsent | Open tasks out of 10,000 | 50 messages |\n| --- | --- | --- |");
    let machine = Machine::open(&dir.join("m3.db"))?;
    demo::install(&machine)?;
    let socket = dir.join("s3");
    machine.listen(&socket)?;
    machine.write(|w| {
        w.apply(insert("projects", json!({"id":"p","open":true})))?;
        for n in 0..10_000 {
            w.apply(insert(
                "tasks",
                json!({"id":format!("t{n}"),"project":"p","title":&TEXT[..40],"done":n % 10 != 0}),
            ))?;
        }
        (0..500).try_for_each(|n| w.apply(message(0, n, TEXT)))
    })?;
    let remote = Remote::open(&dir.join("r3.db"))?;
    let chat = messages("d0", 50);
    for query in [
        Query::table("tasks"),
        Query::table("projects"),
        open_tasks(),
        chat.clone(),
    ] {
        remote.subscribe(&query)?;
    }
    remote.connect(&socket)?;
    remote.settle()?;
    remote.disconnect();
    let mut made = 0;
    for count in [0, 10, 100, 1000] {
        while made < count {
            remote.call(
                "tasks",
                "add",
                json!({"id":format!("n{made}"),"project":"p","title":"x"}),
            )?;
            made += 1;
        }
        let time = |query: &Query| -> Result<String> {
            let mut times = Vec::new();
            for _ in 0..50 {
                let start = Instant::now();
                remote.read(query)?;
                times.push(start.elapsed());
            }
            Ok(median(times))
        };
        println!("| {count} | {} | {} |", time(&open_tasks())?, time(&chat)?);
    }
    machine.stop();
    Ok(())
}

fn main() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("query-sync-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let result = traffic(&dir)
        .and_then(|()| fanout(&dir))
        .and_then(|()| preview(&dir));
    std::fs::remove_dir_all(&dir)?;
    result
}

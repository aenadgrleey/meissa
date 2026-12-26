//! A real Machine behind a socket that breaks on demand.
use super::*;
use anyhow::Context;
use meissa_sdk::Machine;
use provider_tests::ClaudeServer;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    task::JoinHandle,
    time::timeout,
};

const WAIT: Duration = Duration::from_secs(20);

struct Host {
    machine: Machine,
    path: PathBuf,
    /// Bytes left before every connection breaks.
    budget: Arc<AtomicI64>,
}

impl Host {
    fn open(root: &Path) -> Result<Self> {
        Ok(Self {
            machine: Machine::open(&root.join("machine.db"))?,
            path: root.join("peer.sock"),
            budget: Arc::new(AtomicI64::new(i64::MAX)),
        })
    }

    /// Serve connections through a relay until the task is aborted.
    fn serve(self) -> Result<JoinHandle<()>> {
        let _ = std::fs::remove_file(&self.path);
        let listener = UnixListener::bind(&self.path)?;
        let Self {
            mut machine,
            budget,
            ..
        } = self;
        Ok(tokio::spawn(async move {
            while let Ok((peer, _)) = listener.accept().await {
                let (relay, end) = UnixStream::pair().unwrap();
                machine.accept(end).unwrap();
                tokio::spawn(pump(peer, relay, budget.clone()));
            }
        }))
    }
}

async fn pump(mut a: UnixStream, mut b: UnixStream, budget: Arc<AtomicI64>) {
    let (mut one, mut two) = ([0; 64], [0; 64]);
    loop {
        let (n, down) = tokio::select! {
            n = a.read(&mut one) => (n.unwrap_or(0), false),
            n = b.read(&mut two) => (n.unwrap_or(0), true),
        };
        if n == 0 || budget.fetch_sub(n as i64, Ordering::Relaxed) <= 0 {
            return;
        }
        let sent = match down {
            true => a.write_all(&two[..n]).await,
            false => b.write_all(&one[..n]).await,
        };
        if sent.is_err() {
            return;
        }
    }
}

async fn setup(client: &MeissaClient, binary: impl Into<PathBuf>, home: &Path) -> Result<DialogId> {
    let home = home.join("profile");
    let actor = &client.actor;
    actor.add_claude("local", binary.into(), home, None).await?;
    actor.add_agent("writer", "local", "").await?;
    actor.create_dialog("writer").await
}

fn texts(messages: &Rows<Message>) -> Vec<String> {
    let rows = messages.rows.iter();
    rows.map(|row| {
        let text = row.text.as_deref().unwrap_or_default();
        match row.kind {
            MessageKind::Message => format!("{text} ({:?})", row.status),
            MessageKind::Answer => format!("= {text} ({:?})", row.status),
            MessageKind::Switch => format!("agent {}", row.agent.as_ref().unwrap()),
            MessageKind::Notice => format!("{:?}", row.notice.as_ref().unwrap()),
        }
    })
    .collect()
}

/// Wait for a value that fits, or show the last one that did not.
async fn until<T: Clone + PartialEq + std::fmt::Debug>(
    live: &mut Live<T>,
    fits: impl Fn(&T) -> bool,
) -> Result<T> {
    let mut last = None;
    let found = timeout(WAIT, async {
        loop {
            let value = live.next().await?;
            if fits(&value) {
                return Ok::<_, anyhow::Error>(value);
            }
            last = Some(value);
        }
    })
    .await;
    found.map_err(|_| anyhow::anyhow!("Never came. Last value {last:?}"))?
}

#[tokio::test]
async fn a_screen_sees_one_table_from_question_to_answer() -> Result<()> {
    let server = ClaudeServer::start().await?;
    let host = Host::open(server.path())?;
    let path = host.path.clone();
    let task = host.serve()?;
    let client = MeissaClient::open(Channel::Socket(path)).await?;
    let mut dialogs = client.storage.dialogs();
    let none = dialogs.next().await?;
    assert_eq!((none.rows.len(), none.is_complete), (0, true));
    let dialog = setup(&client, server.launcher(), server.path()).await?;
    // An action returns after its rows have arrived, so a new query has them at once.
    for _ in 0..20 {
        let id = client.actor.create_dialog("writer").await?;
        let list = client.storage.dialogs().next().await?;
        assert!(list.rows.iter().any(|d| d.id == id));
    }
    let known = until(&mut dialogs, |list| !list.rows.is_empty())
        .await?
        .rows;
    assert_eq!((known[0].id, known[0].working()), (dialog, false));
    assert_eq!(client.storage.agents().get().await?.rows[0].name, "writer");

    let mut chat = client.storage.messages(dialog, 50);
    client.actor.send(dialog, "survive").await?;
    // The write is visible as soon as it returns.
    let now = chat.get().await?;
    assert!(texts(&now)[1].starts_with("survive"), "{now:?}");
    let writing = until(&mut chat, |m| {
        texts(m).last().is_some_and(|t| t == "= пр (Working)")
    })
    .await?;
    assert!(
        until(&mut dialogs, |list| list.rows[0].working())
            .await
            .is_ok()
    );
    assert!(writing.is_complete);
    // The unfinished answer counts as one of the rows you asked for.
    let two = client.storage.messages(dialog, 2).get().await?;
    assert_eq!(two.rows, writing.rows[1..]);
    server.release();
    let end = until(&mut chat, |m| {
        texts(m) == ["agent writer", "survive (Done)", "= привет (Done)"]
    })
    .await?;
    assert_eq!(writing.rows[2].id, end.rows[2].id);
    assert!(
        client
            .storage
            .messages(DialogId::nil(), 5)
            .get()
            .await
            .is_err()
    );
    assert!(
        client
            .actor
            .set_model(dialog, Some("-x".into()))
            .await
            .is_err()
    );
    client.actor.set_model(dialog, Some("m".into())).await?;
    let list = client.storage.dialog_settings().get().await?.rows;
    let own = list.iter().find(|s| s.dialog == dialog).unwrap();
    assert_eq!(own.model.as_deref(), Some("m"));
    task.abort();
    Ok(())
}

#[tokio::test]
async fn asking_for_more_loads_only_what_is_missing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let host = Host::open(root.path())?;
    let (path, budget) = (host.path.clone(), host.budget.clone());
    let task = host.serve()?;
    let open = || MeissaClient::open(Channel::Socket(path.clone()));
    let client = open().await?;
    let dialog = setup(&client, "/nonexistent", root.path()).await?;
    // Finished rows. Waiting commands are always sent again.
    for _ in 0..1000 {
        client.actor.cancel(dialog).await?;
    }
    let other = open().await?;
    let mut chat = other.storage.messages(dialog, 5);
    let first = chat.get().await?;
    assert_eq!((first.rows.len(), first.is_complete), (5, true));
    let spent = || i64::MAX - budget.load(Ordering::Relaxed);
    for last in [300, 600, 900] {
        budget.store(i64::MAX, Ordering::Relaxed);
        // The old value goes away once the new one is there.
        chat = other.storage.messages(dialog, last);
        let now = chat.get().await?;
        let more = spent();
        assert_eq!((now.rows.len(), now.is_complete), (last as usize, true));
        assert!(now.rows.ends_with(&first.rows));
        budget.store(i64::MAX, Ordering::Relaxed);
        chat.get().await?;
        let again = spent();
        assert!(again * 3 < more, "{again} of {more} bytes");
    }
    // Fewer rows than asked for. The dialog starts here.
    let all = other.storage.messages(dialog, 2000).get().await?;
    assert_eq!((all.rows.len(), all.is_complete), (1001, true));
    assert_eq!(all, client.storage.messages(dialog, ALL).get().await?);
    task.abort();
    Ok(())
}

#[tokio::test]
async fn without_machine_the_rows_stay_and_say_what_is_missing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let host = Host::open(root.path())?;
    let (path, budget) = (host.path.clone(), host.budget.clone());
    let task = host.serve()?;
    let client = MeissaClient::open(Channel::Socket(path.clone())).await?;
    let dialog = setup(&client, "/nonexistent", root.path()).await?;
    for _ in 0..300 {
        client.actor.cancel(dialog).await?;
    }
    drop(client);
    let client = MeissaClient::open(Channel::Socket(path.clone())).await?;
    let small = client.storage.messages(dialog, 10);
    assert_eq!(small.get().await?.rows.len(), 10);
    let mut connection = client.connection();
    task.abort();
    let _ = task.await;
    std::fs::remove_file(&path)?;
    budget.store(0, Ordering::Relaxed);

    // Reading does not fail, even while the loss is still unnoticed.
    assert_eq!(client.storage.dialogs().get().await?.rows.len(), 1);
    until(&mut connection, |c| *c != Connection::Online).await?;
    assert_eq!(client.storage.dialogs().get().await?.rows.len(), 1);
    assert!(small.get().await?.is_complete);
    let mut all = client.storage.messages(dialog, ALL);
    let part = all.next().await?;
    assert!(part.rows.len() >= 10 && !part.is_complete, "{part:?}");
    assert_eq!(all.get().await?, part);
    let error = client.actor.send(dialog, "lost").await.unwrap_err();
    assert!(error.to_string().contains("Nothing was sent"), "{error}");
    assert!(MeissaClient::open(Channel::Socket(path)).await.is_err());

    // Machine is back. The missing rows come, nobody asks again.
    let task = Host::open(root.path())?.serve()?;
    until(&mut connection, |c| *c == Connection::Online).await?;
    let full = until(&mut all, |m| m.is_complete).await?;
    assert_eq!(full.rows.len(), 301);
    client.actor.send(dialog, "again").await?;
    let now = all.get().await?;
    assert!(!texts(&now).iter().any(|t| t.contains("lost")));
    assert!(texts(&now).iter().any(|t| t.starts_with("again")));
    task.abort();
    Ok(())
}

/// Whatever breaks, a window must end up with what Machine has, and at every
/// moment its rows are in order and without repeats.
#[tokio::test(flavor = "multi_thread")]
async fn windows_survive_a_connection_that_keeps_breaking() -> Result<()> {
    let seeds = std::env::var("SEEDS").ok().and_then(|s| s.parse().ok());
    let mut breaks = 0;
    for seed in 0..seeds.unwrap_or(8) {
        let mut random = fastrand::Rng::with_seed(seed);
        let root = tempfile::tempdir()?;
        let mut host = Host::open(root.path())?;
        let steady = Channel::Embedded(host.machine.client().await?);
        let steady = MeissaClient::open(steady).await?;
        let (path, budget) = (host.path.clone(), host.budget.clone());
        let task = host.serve()?;
        let a = setup(&steady, "/nonexistent", root.path()).await?;
        let ids = [a, steady.actor.create_dialog("writer").await?];
        let shaky = MeissaClient::open(Channel::Socket(path)).await?;
        let mut windows = Vec::new();
        for step in 0..120 {
            let id = ids[random.usize(0..2)];
            match random.u8(0..12) {
                0..=4 => drop(steady.actor.send(id, format!("{step}")).await?),
                5 => steady.actor.retry(id).await?,
                6 => steady.actor.cancel(id).await?,
                7 => steady.actor.switch_agent(id, "writer").await?,
                8 => {
                    let last = random.u32(1..40);
                    windows.push((id, last, shaky.storage.messages(id, last)));
                }
                9 if windows.len() > 1 => {
                    windows.swap_remove(random.usize(0..windows.len()));
                }
                10 => {
                    // Scroll up.
                    if let Some((id, last, rows)) = windows.last_mut() {
                        *last += random.u32(1..60);
                        *rows = shaky.storage.messages(*id, *last);
                    }
                }
                _ => {
                    breaks += 1;
                    budget.store(random.i64(0..20_000), Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_millis(random.u64(0..4))).await;
                    if random.bool() {
                        budget.store(i64::MAX, Ordering::Relaxed);
                    }
                }
            }
            for (_, last, rows) in &windows {
                let now = rows.get().await?.rows;
                let keys: Vec<_> = now.iter().map(|r| r.key).collect();
                assert!(keys.is_sorted_by(|a, b| a < b), "seed {seed}, step {step}");
                assert!(keys.len() <= *last as usize);
            }
        }
        budget.store(i64::MAX, Ordering::Relaxed);
        for (id, last, rows) in &mut windows {
            timeout(WAIT, async {
                // The stories leave work behind that Machine may still finish.
                loop {
                    let all = steady.storage.messages(*id, ALL).get().await?.rows;
                    let now = rows.get().await?;
                    let start = all.len().saturating_sub(*last as usize);
                    if now.is_complete && now.rows == all[start..] {
                        return Ok::<_, anyhow::Error>(());
                    }
                    let _ = timeout(Duration::from_millis(50), rows.next()).await;
                }
            })
            .await
            .with_context(|| format!("seed {seed}"))??;
        }
        task.abort();
    }
    assert!(breaks > 0);
    Ok(())
}

#[tokio::test]
async fn a_closed_window_catches_up_when_it_opens_again() -> Result<()> {
    let root = tempfile::tempdir()?;
    let host = Host::open(root.path())?;
    let (path, budget) = (host.path.clone(), host.budget.clone());
    let task = host.serve()?;
    let open = || MeissaClient::open(Channel::Socket(path.clone()));
    let (client, other) = (open().await?, open().await?);
    let dialog = setup(&client, "/nonexistent", root.path()).await?;
    // Each refused cancel leaves a finished row. Commands that wait are few in
    // practice, and those are always sent again.
    for _ in 0..400 {
        other.actor.cancel(dialog).await?;
    }
    let mut rows = other.storage.messages(dialog, ALL);
    until(&mut rows, |m| m.rows.len() == 401).await?;
    drop(client.storage.messages(dialog, ALL).get().await?);
    // Another request makes sure the closed window has been handled.
    client.storage.dialogs().get().await?;
    assert!(!client.handle.state().store.is_live(dialog));
    // More than the newest page, so the saved version has to be right.
    for _ in 0..80 {
        other.actor.cancel(dialog).await?;
    }
    until(&mut rows, |m| m.rows.len() == 481).await?;
    client.storage.dialogs().get().await?;
    let window = client.storage.messages(dialog, ALL);
    let all = window.get().await?;
    assert_eq!(all, other.storage.messages(dialog, ALL).get().await?);

    // After a break only the difference and the newest page are sent.
    let spent = || i64::MAX - budget.load(Ordering::Relaxed);
    budget.store(i64::MAX, Ordering::Relaxed);
    drop(open().await?.storage.messages(dialog, ALL).get().await?);
    let full = spent();
    let mut connection = client.connection();
    budget.store(0, Ordering::Relaxed);
    client.actor.cancel(dialog).await.unwrap_err();
    until(&mut connection, |c| *c != Connection::Online).await?;
    drop((rows, other));
    budget.store(i64::MAX, Ordering::Relaxed);
    until(&mut connection, |c| *c == Connection::Online).await?;
    let again = spent();
    assert!(again * 3 < full, "{again} of {full} bytes");
    assert_eq!(window.get().await?, all);
    task.abort();
    Ok(())
}

#[tokio::test]
async fn activity_before_rows_are_on_does_not_break_the_connection() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut machine = Machine::open(&root.path().join("machine.db"))?;
    // This connection still receives events when the other client writes.
    let early = machine.client().await?;
    let other = Channel::Embedded(machine.client().await?);
    let other = MeissaClient::open(other).await?;
    let dialog = setup(&other, "/nonexistent", root.path()).await?;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let client = MeissaClient::open(Channel::Embedded(early)).await?;
    assert_eq!(client.storage.dialogs().get().await?.rows[0].id, dialog);
    Ok(())
}

#[tokio::test]
async fn settings_changed_elsewhere_arrive_by_themselves() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut machine = Machine::open(&root.path().join("machine.db"))?;
    let one = MeissaClient::open(Channel::Embedded(machine.client().await?)).await?;
    let two = MeissaClient::open(Channel::Embedded(machine.client().await?)).await?;
    let (mut agents, mut own, mut profiles) = (
        two.storage.agents(),
        two.storage.dialog_settings(),
        two.storage.profiles(),
    );
    assert!(agents.next().await?.rows.is_empty());
    let dialog = setup(&one, "/nonexistent", root.path()).await?;
    until(&mut own, |list| list.rows.len() == 1).await?;
    let actor = &one.actor;
    actor
        .set_agent_model("writer", Some("later".into()))
        .await?;
    until(&mut agents, |list| {
        list.rows.first().and_then(|a| a.model.as_deref()) == Some("later")
    })
    .await?;
    actor.set_instructions(dialog, "short").await?;
    until(&mut own, |list| list.rows[0].instructions == "short").await?;
    assert_eq!(own.get().await?.rows[0].model, None);
    // The new name of a profile shows in every list at once.
    actor.rename_profile("local", "home").await?;
    until(&mut profiles, |list| list.rows[0].name == "home").await?;
    let now = two.storage.agents().next().await?;
    assert_eq!(now.rows[0].profile.as_deref(), Some("home"));
    Ok(())
}

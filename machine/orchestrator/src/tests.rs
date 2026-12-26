use super::*;
use crate::{
    decide::{DialogEffect, Effect},
    dialog::Dialog,
};
use anyhow::Result;
use provider_tests::openai;
use tokio::time::{Duration, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

fn create(store: &MachineStore) -> Result<Uuid> {
    let id = Uuid::new_v4();
    store.append(
        id,
        Event::Created(Segment {
            id: Uuid::new_v4(),
            agent: "test".into(),
        }),
    )?;
    Ok(id)
}
fn send(store: &MachineStore, id: Uuid, text: &str) -> Result<()> {
    store.append(id, Event::Message(Uuid::new_v4(), text.into()))?;
    Ok(())
}
fn registries(store: &MachineStore) -> (AgentRegistry, ProviderRegistry) {
    (
        AgentRegistry::open(store.clone()),
        ProviderRegistry::open(store.clone()),
    )
}
async fn drain(store: &MachineStore) -> Result<()> {
    let shutdown = CancellationToken::new();
    shutdown.cancel();
    timeout(
        Duration::from_secs(10),
        MachineOrchestrator::new(store.clone()).run(shutdown),
    )
    .await?
}
#[tokio::test]
async fn openai_rebuilds_text_context_across_restarts() -> Result<()> {
    let server = openai::Server::start().await;
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("lab.db");
    let id = {
        let store = MachineStore::open(&path)?;
        assert!(MachineStore::open(&path).is_err());
        let (agents, providers) = registries(&store);
        assert!(agents.list()?.is_empty());
        assert!(agents.add("test", "unknown", "").is_err());
        providers.add("local", ProviderConfig::Fixture(server.port))?;
        agents.add("test", "local", "")?;
        let id = create(&store)?;
        send(&store, id, "first")?;
        drain(&store).await?;
        id
    };
    let store = MachineStore::open(&path)?;
    send(&store, id, "next")?;
    drain(&store).await?;
    let req = server.requests();
    assert_eq!(req.len(), 2);
    assert_eq!(
        req[1]["input"],
        json!([
            {"role":"user","content":"first"},
            {"role":"assistant","content":"привет"},
            {"role":"user","content":"next"}
        ])
    );
    assert!(req[1].get("previous_response_id").is_none());
    assert_eq!(
        store
            .journal()
            .since(0)?
            .iter()
            .filter(|r| matches!(r.envelope.event, Event::Answer { .. }))
            .count(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn busy_dialog_batches_three_inputs_and_does_not_block_another() -> Result<()> {
    let server = openai::Server::start().await;
    let temp = tempfile::tempdir()?;
    let store = MachineStore::open(&temp.path().join("lab.db"))?;
    let (agents, providers) = registries(&store);
    providers.add("local", ProviderConfig::Fixture(server.port))?;
    agents.add("test", "local", "")?;
    let first = create(&store)?;
    let second = create(&store)?;
    let mut deltas = store.live();
    let shutdown = CancellationToken::new();
    let task = tokio::spawn(MachineOrchestrator::new(store.clone()).run(shutdown.clone()));
    send(&store, first, "stall")?;
    assert_eq!(
        timeout(Duration::from_secs(5), deltas.recv())
            .await??
            .dialog,
        first
    );
    for text in ["B", "C", "D"] {
        send(&store, first, text)?;
    }
    send(&store, second, "independent")?;
    assert_eq!(
        timeout(Duration::from_secs(5), deltas.recv())
            .await??
            .dialog,
        second
    );
    store.append(first, Event::Cancel)?;
    shutdown.cancel();
    timeout(Duration::from_secs(5), task).await???;
    let req = server.requests();
    assert_eq!(req.len(), 3);
    assert_eq!(req[2]["input"].as_array().unwrap().len(), 3);
    assert_eq!(req[2]["input"][0]["content"], "B");
    assert_eq!(req[2]["input"][2]["content"], "D");
    let log = store.journal().since(0)?;
    let command = log
        .iter()
        .find(|r| matches!(r.envelope.event, Event::Cancel))
        .unwrap();
    let effects: Vec<_> = log
        .iter()
        .filter(|r| r.envelope.caused_by == Some(command.envelope.id))
        .map(|r| &r.envelope.event)
        .collect();
    assert!(matches!(
        effects.as_slice(),
        [Event::CommandAccepted, Event::Cancelled]
    ));
    let last = log.last().unwrap();
    let batch = log
        .iter()
        .find(|r| Some(r.envelope.id) == last.envelope.caused_by)
        .unwrap();
    assert!(matches!(&batch.envelope.event,Event::AnswerStarted{messages,..} if messages.len()==3));
    assert!(
        log.iter()
            .any(|r| Some(r.envelope.id) == batch.envelope.caused_by
                && matches!(&r.envelope.event,Event::Message(_,text) if text=="B"))
    );
    Ok(())
}

use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_async, tungstenite::Message as Frame};

#[tokio::test]
async fn subscription_limit_stops_only_this_profile_until_explicit_retry() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let good = openai::Server::start().await;
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("db");
    let first;
    let peer = tokio::spawn(async move {
        let mut inputs = vec![];
        for n in 0..3 {
            let mut ws = accept_async(listener.accept().await?.0).await?;
            let frame = ws.next().await.unwrap()?;
            let v: serde_json::Value = serde_json::from_str(frame.to_text()?)?;
            inputs.push(v["input"].clone());
            if n == 0 {
                let error = json!({"type":"error","error":{"code":"subscription_sharing_usage_limit_exceeded","message":"private server detail"}});
                ws.send(Frame::text(error.to_string())).await?;
            } else {
                let response = json!({"type":"response.completed","response":{"id":"r","output":[{"type":"message","content":[{"text":"success"}]}]}});
                ws.send(Frame::text(response.to_string())).await?;
            }
        }
        Ok::<_, anyhow::Error>(inputs)
    });
    {
        let store = MachineStore::open(&path)?;
        let (agents, providers) = registries(&store);
        providers.add("main", ProviderConfig::Fixture(port))?;
        providers.add("other", ProviderConfig::Fixture(good.port))?;
        agents.add("test", "main", "")?;
        agents.add("independent", "other", "")?;
        first = create(&store)?;
        send(&store, first, "first")?;
        drain(&store).await?;
        let events = store.journal().since(0)?;
        assert!(matches!(
            &events.last().unwrap().envelope.event,
            Event::ProviderFailed {
                error: ProviderError::UsageLimitReached { resets_at: None },
                retry_at: None,
                ..
            }
        ));
        assert!(
            !serde_json::to_string(&events.last().unwrap().envelope.event)?.contains("private")
        );
    }
    let store = MachineStore::open(&path)?;
    let second = create(&store)?;
    send(&store, second, "second")?;
    send(&store, first, "later")?;
    let other = Uuid::new_v4();
    store.append(
        other,
        Event::Created(Segment {
            id: Uuid::new_v4(),
            agent: "independent".into(),
        }),
    )?;
    send(&store, other, "unaffected")?;
    drain(&store).await?;
    assert_eq!(good.requests().len(), 1);
    assert_eq!(
        store
            .journal()
            .since(0)?
            .iter()
            .filter(|r| matches!(r.envelope.event, Event::AnswerStarted { .. }))
            .count(),
        2
    );
    store.append(Uuid::nil(), Event::ResumeProvider("main".into()))?;
    drain(&store).await?;
    assert!(store.projections().dialog(first)?.blocked);
    assert!(store.projections().dialog(second)?.blocked);
    store.append(first, Event::Retry)?;
    store.append(second, Event::Retry)?;
    drain(&store).await?;
    let inputs = timeout(Duration::from_secs(3), peer).await???;
    assert_eq!(inputs[0][0]["content"], "first");
    assert!(
        inputs[1..].contains(
            &json!([{"role":"user","content":"first"},{"role":"user","content":"later"}])
        )
    );
    assert!(inputs[1..].contains(&json!([{"role":"user","content":"second"}])));
    assert_eq!(
        store
            .journal()
            .since(0)?
            .iter()
            .filter(|r| matches!(r.envelope.event, Event::Answer { .. }))
            .count(),
        3
    );
    Ok(())
}

#[tokio::test]
async fn unconfirmed_delivery_never_replays_on_retry() -> Result<()> {
    let server = openai::Server::start().await;
    let tmp = tempfile::tempdir()?;
    let store = MachineStore::open(&tmp.path().join("db"))?;
    let (agents, providers) = registries(&store);
    providers.add("local", ProviderConfig::Fixture(server.port))?;
    agents.add("test", "local", "")?;
    let id = create(&store)?;
    send(&store, id, "truncated")?;
    drain(&store).await?;
    assert!(matches!(
        store.journal().since(0)?.last().unwrap().envelope.event,
        Event::ProviderFailed {
            error: ProviderError::DeliveryUnknown,
            ..
        }
    ));
    send(&store, id, "held")?;
    store.append(id, Event::Retry)?;
    drain(&store).await?;
    assert_eq!(server.requests().len(), 1);
    assert!(matches!(
        store.journal().since(0)?.last().unwrap().envelope.event,
        Event::DeliveryUncertain { .. }
    ));
    Ok(())
}

#[test]
fn automatic_resume_requires_a_future_deadline() {
    use ProviderError::*;
    let pause = |error| {
        let mut p = policy::ProviderAvailability::default();
        p.apply(&policy::failure("test".into(), error, 100));
        p.next().map(|(_, at)| at)
    };
    assert_eq!(
        pause(RateLimited {
            retry_after: Some(45)
        }),
        Some(145)
    );
    assert_eq!(
        pause(UsageLimitReached {
            resets_at: Some(999)
        }),
        None
    );
    for e in [
        RateLimited { retry_after: None },
        UsageLimitReached {
            resets_at: Some(90),
        },
        AuthenticationRequired,
        Unavailable,
    ] {
        assert!(policy::shared(&e));
        assert_eq!(pause(e), None);
    }
    assert!(!policy::shared(&ContextOverflow));
    assert!(!policy::shared(&DeliveryUnknown));
}

#[tokio::test]
async fn websocket_alternates_two_dialogs_then_rebuilds_roles_after_restart() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let temp = tempfile::tempdir()?;
    let store = MachineStore::open(&temp.path().join("db"))?;
    let (agents, providers) = registries(&store);
    providers.add("local", ProviderConfig::Fixture(port))?;
    agents.add("test", "local", "")?;
    let id = create(&store)?;
    let other = create(&store)?;
    let task = tokio::spawn(async move {
        let mut sockets = Vec::new();
        for (index, input, parent) in [
            (0, "first", None),
            (1, "other", None),
            (0, "warm", Some("first")),
            (1, "again", Some("other")),
            (2, "cold", None),
        ] {
            if index == sockets.len() {
                sockets.push(accept_async(listener.accept().await?.0).await?);
            }
            let ws = &mut sockets[index];
            let frame = ws.next().await.unwrap()?;
            let v: serde_json::Value = serde_json::from_str(frame.to_text()?)?;
            assert!(v.get("stream_id").is_none());
            assert_eq!(
                v.get("previous_response_id"),
                parent.map(|p| json!(p)).as_ref()
            );
            if index == 2 {
                assert_eq!(v["input"].as_array().unwrap().len(), 5);
                assert_eq!(v["input"][0]["content"], "first");
                assert_eq!(v["input"][1], json!({"role":"assistant","content":"ok"}));
                assert_eq!(v["input"][2]["content"], "warm");
                assert_eq!(v["input"][4]["content"], "cold");
            } else {
                assert_eq!(v["input"], json!([{"role":"user","content":input}]));
            }
            let response = json!({"type":"response.completed","response":{"id":input,"output":[{"type":"message","role":"assistant","content":[{"text":"ok"}]}]}});
            ws.send(Frame::text(response.to_string())).await?;
        }
        Ok::<_, anyhow::Error>(())
    });
    let mut changes = store.subscribe();
    let shutdown = CancellationToken::new();
    let orchestrator = tokio::spawn(MachineOrchestrator::new(store.clone()).run(shutdown.clone()));
    for (id, input) in [
        (id, "first"),
        (other, "other"),
        (id, "warm"),
        (other, "again"),
    ] {
        let start = store.append(id, Event::Message(Uuid::new_v4(), input.into()))?;
        timeout(Duration::from_secs(5), async {
            loop {
                changes.changed().await?;
                if store
                    .journal()
                    .since(start)?
                    .iter()
                    .any(|r| matches!(r.envelope.event, Event::Answer { .. }))
                {
                    break;
                }
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
    }
    shutdown.cancel();
    orchestrator.await??;
    send(&store, id, "cold")?;
    drain(&store).await?;
    timeout(Duration::from_secs(3), task).await???;
    Ok(())
}

#[test]
fn event_and_checkpoint_rollback_together_without_notification() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = MachineStore::open(&temp.path().join("db"))?;
    let changes = store.subscribe();
    store.db().execute_batch("CREATE TRIGGER interrupt_checkpoint BEFORE INSERT ON driver_checkpoints BEGIN SELECT RAISE(ABORT,'disk failure'); END;")?;
    let id = Uuid::new_v4();
    let event = Event::AnswerStarted {
        segment: Uuid::new_v4(),
        messages: vec![Uuid::new_v4()],
    };
    assert!(
        store
            .commit(
                id,
                store::Entry {
                    checkpoint: Some("opaque".into()),
                    ..event.into()
                }
            )
            .is_err()
    );
    assert!(store.journal().since(0)?.is_empty());
    assert!(!changes.has_changed()?);
    Ok(())
}

/// One dialog that no orchestrator touches. Tests play the results themselves.
struct Bench {
    dir: tempfile::TempDir,
    store: MachineStore,
    id: Uuid,
}

impl Bench {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let store = MachineStore::open(&dir.path().join("db"))?;
        let (agents, providers) = registries(&store);
        providers.add("local", ProviderConfig::OpenAi { account: None })?;
        agents.add("test", "local", "")?;
        let id = create(&store)?;
        Ok(Self { dir, store, id })
    }
    fn dialog(&self) -> Result<Dialog> {
        self.store.projections().dialog(self.id)
    }
    fn message(&self, text: &str) -> Result<Uuid> {
        let message = Uuid::new_v4();
        self.store
            .append(self.id, Event::Message(message, text.into()))?;
        Ok(message)
    }
    fn switch(&self) -> Result<Uuid> {
        let id = Uuid::new_v4();
        let agent = "test".into();
        self.store
            .append(self.id, Event::Switch(Segment { id, agent }))?;
        Ok(id)
    }
    fn commit(&self, event: impl Into<store::Entry>) -> Result<Uuid> {
        Ok(self.store.commit(self.id, event.into())?.1)
    }
    fn start(&self, messages: &[Uuid]) -> Result<Uuid> {
        self.commit(Event::AnswerStarted {
            segment: self.dialog()?.segment,
            messages: messages.to_vec(),
        })
    }
    fn answer(&self, start: Uuid, text: &str) -> Result<Uuid> {
        self.commit(store::Entry::from(Event::Answer { text: text.into() }).caused_by(start))
    }
    fn effects(&self) -> Result<Vec<DialogEffect>> {
        let mut scheduling = scheduling::SchedulingState::new(&self.store);
        // The second pass is an ordinary one, not a restart.
        scheduling.refresh()?;
        scheduling.refresh()?;
        Ok(decide::decide(scheduling.open_work(|_| false))
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::Dialog(_, effect) => Some(effect),
                _ => None,
            })
            .collect())
    }
    /// The kind, text and status of every message, as a reader of the table sees it.
    fn rows(&self) -> Result<Vec<String>> {
        Ok(self
            .store
            .db()
            .prepare(
                "SELECT kind||':'||coalesce(text,'')||':'||status FROM messages
                 WHERE dialog=? AND kind IN ('message','answer') ORDER BY seq",
            )?
            .query_map([self.id.to_string()], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
}

#[test]
fn a_started_batch_keeps_its_messages_until_its_own_answer() -> Result<()> {
    let b = Bench::new()?;
    let first = b.message("first")?;
    let later = b.message("later")?;
    assert!(b.start(&[later]).is_err());
    assert!(b.start(&[later, first]).is_err());
    assert!(b.start(&[]).is_err());
    let start = b.start(&[first])?;
    assert!(b.start(&[later]).is_err());
    assert_eq!(
        b.rows()?,
        ["message:first:working", "message:later:waiting"]
    );

    // Losing the provider and retrying never changes the selection.
    let segment = b.dialog()?.segment;
    b.commit(Event::DeliveryUncertain { segment })?;
    assert!(b.dialog()?.blocked);
    b.store.append(b.id, Event::Retry)?;
    let d = b.dialog()?;
    assert!(!d.blocked);
    assert_eq!(d.attempt.unwrap().id, start);
    assert_eq!(d.attempt_batch()?, d.message_batch(&[first])?);

    // An answer to something else is not stored at all.
    let before = *b.store.subscribe().borrow();
    assert!(b.answer(first, "unknown cause").is_err());
    let command = b.store.journal().since(0)?.last().unwrap().envelope.id;
    assert!(b.answer(command, "stale").is_err());
    assert_eq!(*b.store.subscribe().borrow(), before);
    b.answer(start, "ok")?;
    assert_eq!(
        b.rows()?,
        [
            "message:first:done",
            "message:later:waiting",
            "answer:ok:done"
        ]
    );
    assert_eq!(b.effects()?, [DialogEffect::Send(vec![later])]);
    Ok(())
}

#[test]
fn a_definite_failure_returns_messages_and_a_cancel_closes_them() -> Result<()> {
    let b = Bench::new()?;
    let message = b.message("hi")?;
    b.start(&[message])?;
    b.commit(Event::ProviderFailed {
        provider: "local".into(),
        error: ProviderError::DeliveryUnknown,
        retry_at: None,
    })?;
    assert_eq!(b.rows()?, ["message:hi:working"]);
    b.commit(Event::ProviderFailed {
        provider: "local".into(),
        error: ProviderError::ContextOverflow,
        retry_at: None,
    })?;
    assert_eq!(b.rows()?, ["message:hi:waiting"]);
    assert!(b.dialog()?.blocked && b.effects()?.is_empty());
    b.store.append(b.id, Event::Retry)?;
    b.start(&[message])?;
    b.commit(Event::Cancelled)?;
    assert_eq!(b.rows()?, ["message:hi:cancelled"]);
    assert!(b.dialog()?.queue.is_empty());
    Ok(())
}

#[test]
fn switches_split_the_queue_into_batches() -> Result<()> {
    let b = Bench::new()?;
    let writer = b.dialog()?.segment;
    let [x, y] = [b.message("x")?, b.message("y")?];
    let next = b.switch()?;
    let z = b.message("z")?;
    let last = b.switch()?;
    assert_eq!(b.effects()?, [DialogEffect::Send(vec![x, y])]);
    assert!(b.dialog()?.message_batch(&[x, y, z]).is_err());
    assert!(b.commit(Event::Switched).is_err());
    let answer = b.answer(b.start(&[x, y])?, "xy")?;

    let request = b.dialog()?.queue[0].id;
    assert_eq!(b.effects()?, [DialogEffect::Summarize(request)]);
    let covers_up_to = answer;
    let summary = |segment| Event::SummaryStarted {
        segment,
        covers_up_to,
    };
    assert!(b.commit(summary(next)).is_err());
    b.commit(summary(writer))?;
    assert_eq!(b.dialog()?.attempt_batch()?.summary_for, Some(answer));
    b.commit(store::Entry {
        summary: Some("private".into()),
        ..Event::SummaryFinished { covers_up_to }.into()
    })?;
    let d = b.dialog()?;
    assert_eq!((d.segment, d.answer, d.attempt), (next, None, None));
    assert!(b.store.projections().history(b.id, &d)?.is_empty());
    assert_eq!(b.effects()?, [DialogEffect::Send(vec![z])]);

    // Without an answer in this segment there is nothing to summarize.
    b.start(&[z])?;
    b.commit(Event::Cancelled)?;
    let request = b.dialog()?.queue[0].id;
    assert_eq!(b.effects()?, [DialogEffect::Switch(request)]);
    b.commit(Event::Switched)?;
    assert_eq!(b.dialog()?.segment, last);
    assert!(b.effects()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn another_orchestrator_cannot_take_the_same_queue_while_running() -> Result<()> {
    let server = openai::Server::start().await;
    let temp = tempfile::tempdir()?;
    let store = MachineStore::open(&temp.path().join("db"))?;
    let (agents, providers) = registries(&store);
    providers.add("local", ProviderConfig::Fixture(server.port))?;
    agents.add("test", "local", "")?;
    let id = create(&store)?;
    let mut deltas = store.live();
    send(&store, id, "stall")?;
    let stop = CancellationToken::new();
    let task = tokio::spawn(MachineOrchestrator::new(store.clone()).run(stop.clone()));
    timeout(Duration::from_secs(5), deltas.recv()).await??;
    let err = drain(&store).await.unwrap_err();
    assert!(err.to_string().contains("already running"));
    assert_eq!(server.requests().len(), 1);
    store.append(id, Event::Cancel)?;
    stop.cancel();
    timeout(Duration::from_secs(5), task).await???;
    // The owner was released. A fresh orchestrator may continue the same dialog.
    send(&store, id, "next")?;
    drain(&store).await?;
    assert_eq!(server.requests().len(), 2);
    assert!(matches!(
        store.journal().since(0)?.last().unwrap().envelope.event,
        Event::Answer { .. }
    ));
    Ok(())
}

#[tokio::test]
async fn replay_finishes_all_pages_before_scheduling_a_dialog() -> Result<()> {
    let server = openai::Server::start().await;
    let temp = tempfile::tempdir()?;
    let store = MachineStore::open(&temp.path().join("db"))?;
    let (agents, providers) = registries(&store);
    providers.add("local", ProviderConfig::Fixture(server.port))?;
    agents.add("test", "local", "")?;
    let id = create(&store)?;
    // Leave a queued message at the end of the first page. The next page
    // contains both the selection and the completed answer.
    for _ in 0..253 {
        store.append(id, Event::Retry)?;
    }
    send(&store, id, "first")?;
    assert_eq!(store.journal().since(0)?.last().unwrap().seq, 256);
    drain(&store).await?;
    let end = store.journal().since(0)?.last().unwrap().seq;
    assert_eq!(end, 258);
    drain(&store).await?;
    assert!(store.journal().since(end)?.is_empty());
    assert_eq!(server.requests().len(), 1);
    Ok(())
}

#[test]
fn feedback_requires_a_real_command_in_this_dialog() -> Result<()> {
    use crate::store::Entry;
    let dir = tempfile::tempdir()?;
    let store = MachineStore::open(&dir.path().join("db"))?;
    let (agents, providers) = registries(&store);
    providers.add("local", ProviderConfig::OpenAi { account: None })?;
    agents.add("test", "local", "")?;
    let id = create(&store)?;
    let other = create(&store)?;
    store.append(id, Event::Cancel)?;
    let command = store.journal().since(0)?.last().unwrap().envelope.id;
    let feedback = || Entry::from(Event::CommandAccepted);
    assert!(store.commit(id, feedback()).is_err());
    assert!(
        store
            .commit(id, feedback().caused_by(Uuid::new_v4()))
            .is_err()
    );
    assert!(store.commit(other, feedback().caused_by(command)).is_err());
    let (_, fact) = store.commit(id, Entry::from(Event::Cancelled).caused_by(command))?;
    assert!(store.commit(id, feedback().caused_by(fact)).is_err());
    assert!(store.append(id, Event::CommandAccepted).is_err());
    assert_eq!(
        store
            .journal()
            .since(0)?
            .iter()
            .filter(|r| !r.envelope.dialog.is_nil())
            .count(),
        4
    );
    Ok(())
}

#[test]
fn a_database_of_another_format_is_refused_and_left_alone() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch(
        "CREATE TABLE events(seq INTEGER PRIMARY KEY, dialog TEXT NOT NULL, payload TEXT NOT NULL);
         INSERT INTO events VALUES(1,'dialog','payload'); PRAGMA user_version=1;",
    )?;
    drop(db);
    let before = std::fs::read(&path)?;
    let error = MachineStore::open(&path).err().unwrap();
    assert!(error.to_string().contains("older version"), "{error:#}");
    assert_eq!(std::fs::read(&path)?, before);
    Ok(())
}

#[test]
fn shared_envelope_excludes_local_positions_and_provider_diagnostics() -> Result<()> {
    let remote = Recipient::Remote(Uuid::new_v4());
    let mut r = Envelope {
        id: Uuid::new_v4(),
        owner_machine: Uuid::new_v4(),
        recipients: Recipients::InScope,
        created_at: 123,
        dialog: Uuid::new_v4(),
        caused_by: None,
        event: Event::AuthProfile(AuthProfileEvent::Deleted {
            profile_id: "internal".into(),
        }),
    };
    assert!(r.for_publication(remote).is_none());
    r.event = Event::CommandAccepted;
    assert!(r.for_publication(remote).is_none());
    r.caused_by = Some(Uuid::new_v4());
    let wire = serde_json::to_value(r.for_publication(remote).unwrap())?;
    assert_eq!(
        wire,
        json!({"owner_machine":r.owner_machine,"recipient":remote,"id":r.id,"dialog":r.dialog,"created_at":123,"caused_by":r.caused_by,"event":"CommandAccepted"})
    );
    let error = policy::classify(dialog_segment::ProviderError::Other("internal".into()));
    r.event = policy::failure("local".to_string(), error, 123);
    assert!(!serde_json::to_string(&r.for_publication(remote).unwrap())?.contains("internal"));
    Ok(())
}

#[test]
fn ephemeral_updates_are_live_only() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let store = MachineStore::open(&path)?;
    let mut live = store.live();
    let changes = store.subscribe();
    let id = Uuid::new_v4();
    let start = Uuid::new_v4();
    let delta = Event::AnswerDelta {
        text: "fragment".into(),
    };
    assert!(store.commit(id, delta.clone().into()).is_err());
    assert!(
        store
            .emit_live(
                id,
                start,
                Event::Answer {
                    text: "final".into()
                }
            )
            .is_err()
    );
    store.emit_live(id, start, delta)?;
    let update = live.try_recv()?;
    assert_eq!(update.caused_by, Some(start));
    assert_eq!(update.owner_machine, store.machine_id());
    assert!(
        update
            .for_publication(Recipient::Remote(Uuid::new_v4()))
            .is_some()
    );
    assert!(
        update
            .for_publication(Recipient::Machine(Uuid::new_v4()))
            .is_none()
    );
    assert!(matches!(update.event,Event::AnswerDelta{text} if text=="fragment"));
    assert!(!changes.has_changed()?);
    assert!(store.journal().since(0)?.is_empty());
    assert!(store.live().try_recv().is_err());
    drop(store);
    assert!(MachineStore::open(&path)?.journal().since(0)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn restart_closes_an_unconfirmed_cancel_once_before_new_work() -> Result<()> {
    use store::Entry;
    let server = openai::Server::start().await;
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("db");
    let (id, cancel, after) = {
        let store = MachineStore::open(&path)?;
        let (agents, providers) = registries(&store);
        providers.add("local", ProviderConfig::Fixture(server.port))?;
        agents.add("test", "local", "")?;
        let id = create(&store)?;
        store.append(id, Event::Cancel)?;
        let cancel = store.journal().since(0)?.last().unwrap().envelope.id;
        let (after, _) = store.commit(id, Entry::from(Event::CommandAccepted).caused_by(cancel))?;
        (id, cancel, after)
    };
    let store = MachineStore::open(&path)?;
    send(&store, id, "next")?;
    drain(&store).await?;
    let log = store.journal().since(after)?;
    assert!(matches!(
        log[1].envelope.event,
        Event::CommandFailed {
            reason: FailureReason::CancellationNotConfirmed
        }
    ));
    assert_eq!(log[1].envelope.caused_by, Some(cancel));
    assert!(matches!(
        log.last().unwrap().envelope.event,
        Event::Answer { .. }
    ));
    drain(&store).await?;
    assert!(store.journal().since(log.last().unwrap().seq)?.is_empty());
    assert_eq!(server.requests().len(), 1);
    Ok(())
}

#[test]
fn answer_racing_cancel_commits_checkpoint_and_feedback_atomically() -> Result<()> {
    use store::Entry;
    let tmp = tempfile::tempdir()?;
    let store = MachineStore::open(&tmp.path().join("db"))?;
    let (agents, providers) = registries(&store);
    providers.add("local", ProviderConfig::OpenAi { account: None })?;
    agents.add("test", "local", "")?;
    let id = create(&store)?;
    let message = Uuid::new_v4();
    store.append(id, Event::Message(message, "first".into()))?;
    let (_, start) = store.commit(
        id,
        Event::AnswerStarted {
            segment: store.projections().dialog(id)?.segment,
            messages: vec![message],
        }
        .into(),
    )?;
    store.append(id, Event::Cancel)?;
    let cancel = store.journal().since(0)?.last().unwrap().envelope.id;
    let (after, _) = store.commit(id, Entry::from(Event::CommandAccepted).caused_by(cancel))?;
    let completion = || {
        executor::decide_completion(
            Entry {
                checkpoint: Some("cursor".into()),
                ..Entry::from(Event::Answer {
                    text: "done".into(),
                })
                .caused_by(start)
            },
            Some(cancel),
        )
    };
    let changes = store.subscribe();
    store.db().execute_batch(
        "CREATE TRIGGER interrupt_feedback BEFORE INSERT ON events
        WHEN NEW.payload LIKE '%CommandFailed%' BEGIN SELECT RAISE(ABORT, 'disk failure'); END;",
    )?;
    assert!(store.commit_all(id, completion()).is_err());
    assert!(store.journal().since(after)?.is_empty());
    assert!(!changes.has_changed()?);
    store
        .db()
        .execute_batch("DROP TRIGGER interrupt_feedback")?;
    store.commit_all(id, completion())?;
    let log = store.journal().since(after)?;
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].envelope.caused_by, Some(start));
    assert_eq!(store.journal().checkpoint(id, log[0].seq)?, "cursor");
    assert_eq!(log[1].envelope.caused_by, Some(cancel));
    assert!(matches!(
        log[1].envelope.event,
        Event::CommandFailed {
            reason: FailureReason::CancellationNotConfirmed
        }
    ));
    assert_eq!(*changes.borrow(), log[1].seq);
    Ok(())
}

#[tokio::test]
async fn result_write_failure_stops_dispatch_without_resending() -> Result<()> {
    let server = openai::Server::start().await;
    let dir = tempfile::tempdir()?;
    let store = MachineStore::open(&dir.path().join("db"))?;
    let (agents, providers) = registries(&store);
    providers.add("local", ProviderConfig::Fixture(server.port))?;
    agents.add("test", "local", "")?;
    let id = create(&store)?;
    send(&store, id, "once")?;
    store.db().execute_batch(
        r#"CREATE TRIGGER fail_answer BEFORE INSERT ON events
        WHEN NEW.payload LIKE '%"Answer":%' BEGIN SELECT RAISE(ABORT, 'result write failed'); END;"#,
    )?;
    let error = drain(&store).await.unwrap_err();
    assert!(
        error.to_string().contains("result write failed"),
        "{error:#}"
    );
    assert_eq!(server.requests().len(), 1);
    assert!(matches!(
        store.journal().since(0)?.last().unwrap().envelope.event,
        Event::AnswerStarted { .. }
    ));
    Ok(())
}

#[tokio::test]
async fn imported_history_survives_restart_without_executing_old_turns() -> Result<()> {
    let server = openai::Server::start().await;
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("context.db");
    let dialog = Uuid::new_v4();
    {
        let store = MachineStore::open(&path)?;
        let (agents, providers) = registries(&store);
        providers.add("local", ProviderConfig::Fixture(server.port))?;
        agents.add("test", "local", "")?;
        store.create_with_context(
            dialog,
            Segment {
                id: Uuid::new_v4(),
                agent: "test".into(),
            },
            &[("old question".into(), "old answer".into())],
        )?;
        send(&store, dialog, "current")?;
    }
    let store = MachineStore::open(&path)?;
    drain(&store).await?;
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0]["input"],
        json!([
            {"role":"user","content":"old question"},
            {"role":"assistant","content":"old answer"},
            {"role":"user","content":"current"}
        ])
    );
    let records = store.journal().since(0)?;
    assert_eq!(
        records
            .iter()
            .filter(|r| matches!(r.envelope.event, Event::Message(..)))
            .count(),
        1
    );
    let start = records
        .iter()
        .find(|r| matches!(r.envelope.event, Event::AnswerStarted { .. }))
        .unwrap();
    assert!(store.cancel_answer(dialog, start.envelope.id).is_err());
    assert_eq!(store.journal().since(0)?.len(), records.len());
    Ok(())
}

async fn exercise_exec(approve: bool, disconnect: bool) -> Result<()> {
    let server = openai::Server::start().await;
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("exec.db");
    let marker = temp.path().join("marker");
    let store = MachineStore::open(&path)?;
    let (agents, providers) = registries(&store);
    providers.add("local", ProviderConfig::Fixture(server.port))?;
    agents.add("test", "local", "")?;
    let id = create(&store)?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let prompt = if disconnect { "exec-drop" } else { "exec-test" };
    let _registration = store.send_with_exec(id, prompt.into(), temp.path().to_owned(), tx)?;
    let review = async {
        let request = rx.recv().await.unwrap();
        assert_eq!(request.cwd, temp.path().canonicalize()?);
        assert_eq!(request.argv, ["/usr/bin/touch", "marker"]);
        assert!(!marker.exists());
        let state: String = store.db().query_row(
            "SELECT status FROM exec_calls WHERE id=?",
            [request.id.to_string()],
            |r| r.get(0),
        )?;
        assert_eq!(state, "requested");
        request.decision.send(approve).unwrap();
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(12), async {
        tokio::try_join!(drain(&store), review)
    })
    .await??;
    let expected = if approve { "exited" } else { "denied" };
    assert_eq!(marker.exists(), approve);
    let calls = server.requests();
    assert_eq!(calls.len(), 2);
    let result: String = store
        .db()
        .query_row("SELECT result FROM exec_calls", [], |r| r.get(0))?;
    assert_eq!(calls[1]["input"][0]["output"], result);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&result)?["status"],
        expected
    );
    let records = store.journal().since(0)?;
    assert!(!records.iter().any(|r| matches!(
        r.envelope.event,
        Event::ToolCallStarted { .. } | Event::ToolCallFinished { .. }
    )));
    if disconnect {
        assert!(matches!(
            records.last().unwrap().envelope.event,
            Event::ProviderFailed {
                error: ProviderError::DeliveryUnknown,
                ..
            }
        ));
        std::fs::remove_file(&marker)?;
        drop(agents);
        drop(providers);
        drop(store);
        let store = MachineStore::open(&path)?;
        drain(&store).await?;
        store.append(id, Event::Retry)?;
        drain(&store).await?;
        assert!(!marker.exists());
        assert_eq!(server.requests().len(), 2);
    } else {
        assert!(
            matches!(&records.last().unwrap().envelope.event,Event::Answer{text} if text==expected)
        );
        send(&store, id, "plain turn")?;
        drain(&store).await?;
        assert!(server.requests()[2].get("tools").is_none());
    }
    Ok(())
}

#[tokio::test]
async fn exec_requires_approval_and_returns_a_persisted_result() -> Result<()> {
    exercise_exec(true, false).await
}
#[tokio::test]
async fn denied_exec_never_starts_a_process() -> Result<()> {
    exercise_exec(false, false).await
}
#[tokio::test]
async fn interrupted_followup_never_repeats_the_command() -> Result<()> {
    exercise_exec(true, true).await
}

#[test]
fn projection_failure_rolls_back_the_entire_write_without_a_wake() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = MachineStore::open(&dir.path().join("db"))?;
    let (agents, providers) = registries(&store);
    providers.add("local", ProviderConfig::OpenAi { account: None })?;
    agents.add("test", "local", "")?;
    let id = create(&store)?;
    let changes = store.subscribe();
    let before = *changes.borrow();
    store.db().execute_batch(
        "CREATE TRIGGER fail_projection BEFORE INSERT ON messages
         BEGIN SELECT RAISE(ABORT, 'projection write failed'); END;",
    )?;
    let error = send(&store, id, "rolled back").unwrap_err();
    assert!(error.to_string().contains("projection write failed"));
    assert!(!changes.has_changed()?);
    assert!(store.journal().since(before)?.is_empty());
    assert!(store.projections().dialog(id)?.queue.is_empty());
    store.db().execute_batch("DROP TRIGGER fail_projection")?;
    send(&store, id, "retry")?;
    assert!(changes.has_changed()?);
    assert_eq!(store.projections().dialog(id)?.queue.len(), 1);
    Ok(())
}

/// Every projection row as text.
fn dump(db: &rusqlite::Connection) -> Result<Vec<String>> {
    let mut rows = Vec::new();
    for table in [
        "dialogs",
        "messages",
        "cancels",
        "auth_profiles",
        "profile_names",
        "pause_sources",
        "provider_pauses",
    ] {
        let mut q = db.prepare(&format!("SELECT * FROM {table} ORDER BY 1"))?;
        let columns = q.column_count();
        let mut found = q.query([])?;
        while let Some(row) = found.next()? {
            let values = (0..columns).map(|i| row.get::<_, rusqlite::types::Value>(i));
            let values = values.collect::<rusqlite::Result<Vec<_>>>()?;
            rows.push(format!("{table} {values:?}"));
        }
    }
    Ok(rows)
}

#[test]
fn a_rebuild_gives_the_same_tables_at_every_step() -> Result<()> {
    let b = Bench::new()?;
    let check = || -> Result<()> {
        // The original stays open. Its last transaction is already on disk.
        let copy = b.dir.path().join("copy");
        std::fs::copy(b.dir.path().join("db"), &copy)?;
        rusqlite::Connection::open(&copy)?.pragma_update(None, "user_version", 0)?;
        let rebuilt = MachineStore::open(&copy)?;
        assert_eq!(dump(&rebuilt.db())?, dump(&b.store.db())?);
        Ok(())
    };
    check()?;
    let writer = b.dialog()?.segment;
    let one = b.message("one")?;
    let two = b.message("two")?;
    let later = b.message("three")?;
    check()?;
    let start = b.start(&[one, two])?;
    check()?;
    let answer = b.answer(start, "done")?;
    check()?;
    let d = b.dialog()?;
    assert_eq!(
        b.store.projections().history(b.id, &d)?,
        [(vec!["one".to_owned(), "two".to_owned()], "done".to_owned())]
    );
    let inputs = d.message_batch(&[later])?.inputs;
    let selected = b.store.projections().messages(b.id, &inputs)?;
    assert_eq!((selected[0].id, &*selected[0].text), (later, "three"));
    b.start(&[later])?;
    b.store.append(b.id, Event::Cancel)?;
    let cancel = b.dialog()?.cancels[0];
    check()?;
    b.commit(store::Entry::from(Event::CommandAccepted).caused_by(cancel))?;
    assert_eq!(b.dialog()?.accepted_cancel, Some(cancel));
    check()?;
    b.commit(store::Entry::from(Event::Cancelled).caused_by(cancel))?;
    assert_eq!(b.dialog()?.accepted_cancel, None);
    check()?;
    let next = b.switch()?;
    b.commit(Event::SummaryStarted {
        segment: writer,
        covers_up_to: answer,
    })?;
    check()?;
    b.commit(store::Entry {
        summary: Some("private".into()),
        ..Event::SummaryFinished {
            covers_up_to: answer,
        }
        .into()
    })?;
    b.message("waiting")?;
    b.commit(Event::ProviderFailed {
        provider: "local".into(),
        error: ProviderError::AuthenticationRequired,
        retry_at: None,
    })?;
    check()?;
    let d = b.dialog()?;
    assert_eq!(d.segment, next);
    assert!(d.blocked && d.stop_pending && d.profile_paused && d.profile_stopped);
    assert_eq!(b.store.journal().summary(d.summary.unwrap())?, "private");
    assert_eq!(d.queue.len(), 1);
    Ok(())
}

#[test]
fn a_failed_rebuild_changes_nothing_and_a_current_version_skips_replay() -> Result<()> {
    let b = Bench::new()?;
    // More than one page of the journal.
    for _ in 0..300 {
        b.store.append(b.id, Event::Retry)?;
    }
    b.message("queued")?;
    let path = b.dir.path().join("db");
    let before = dump(&b.store.db())?;
    let Bench {
        dir: _dir, store, ..
    } = b;
    drop(store);

    let db = rusqlite::Connection::open(&path)?;
    let good: String =
        db.query_row("SELECT payload FROM events WHERE seq=290", [], |r| r.get(0))?;
    db.execute("UPDATE events SET payload='invalid' WHERE seq=290", [])?;
    drop(db);
    // Nothing to replay, so the damaged record is never read.
    drop(MachineStore::open(&path)?);

    let db = rusqlite::Connection::open(&path)?;
    db.pragma_update(None, "user_version", 0)?;
    drop(db);
    assert!(MachineStore::open(&path).is_err());
    let db = rusqlite::Connection::open(&path)?;
    assert_eq!(dump(&db)?, before);
    db.execute("UPDATE events SET payload=? WHERE seq=290", [good])?;
    drop(db);
    assert_eq!(dump(&MachineStore::open(&path)?.db())?, before);
    Ok(())
}

#[test]
fn directory_respects_recipients_and_stale_timers_cannot_clear_an_extended_pause() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = MachineStore::open(&dir.path().join("db"))?;
    let (agents, providers) = registries(&store);
    providers.add("local", ProviderConfig::OpenAi { account: None })?;
    agents.add("test", "local", "")?;
    let id = create(&store)?;
    let allowed = Recipient::Remote(Uuid::new_v4());
    let other = Recipient::Remote(Uuid::new_v4());
    let failure = |deadline| Event::ProviderFailed {
        provider: "local".into(),
        error: ProviderError::UsageLimitReached {
            resets_at: deadline,
        },
        retry_at: deadline,
    };
    store.commit(id, failure(Some(100)).into())?;
    store.commit(
        id,
        store::Entry {
            recipients: Recipients::Only(vec![allowed]),
            ..failure(None).into()
        },
    )?;
    store.commit(id, failure(Some(50)).into())?;
    let changes = store.subscribe();
    store.resume_if_due("local".into(), 100)?;
    assert!(!changes.has_changed()?);
    let directory = |recipient| -> Result<_> {
        let mut pauses = ProviderAvailability::default();
        for (_, event) in store.projections().directory_entries(recipient)? {
            pauses.apply(&event);
        }
        Ok(pauses.get("local").map(|(_, deadline)| *deadline))
    };
    assert_eq!(directory(allowed)?, Some(None));
    assert_eq!(directory(other)?, Some(Some(100)));
    store.append(Uuid::nil(), Event::ResumeProvider("local".into()))?;
    assert_eq!(directory(allowed)?, None);
    assert_eq!(directory(other)?, None);
    assert!(
        matches!(store.projections().directory_entries(other)?.as_slice(),[(dialog,Event::Created(_))] if *dialog == id)
    );
    Ok(())
}

#[tokio::test]
async fn each_pass_sees_all_open_work_and_later_writes_wake_another() -> Result<()> {
    let b = Bench::new()?;
    let mut scheduling = scheduling::SchedulingState::new(&b.store);
    let ids = |s: &scheduling::SchedulingState| -> Vec<Uuid> {
        s.open_work(|_| false)
            .dialogs
            .iter()
            .map(|d| d.id)
            .collect()
    };
    let mut open = Vec::new();
    for _ in 0..150 {
        let id = create(&b.store)?;
        send(&b.store, id, "queued")?;
        open.push(id);
    }
    b.store.commit(
        open[0],
        Event::ProviderFailed {
            provider: "local".into(),
            error: ProviderError::Unavailable,
            retry_at: None,
        }
        .into(),
    )?;
    timeout(Duration::from_secs(1), scheduling.changed()).await??;
    scheduling.refresh()?;
    // The bench dialog has no messages. The rest keep their creation order.
    assert_eq!(ids(&scheduling), open);
    assert!(decide::decide(scheduling.open_work(|_| false)).is_empty());

    b.store
        .append(Uuid::nil(), Event::ResumeProvider("local".into()))?;
    timeout(Duration::from_secs(1), scheduling.changed()).await??;
    let through = scheduling.refresh()?;
    b.message("late")?;
    let effects = decide::decide(scheduling.open_work(|id| id == open[0]));
    assert_eq!(effects.len(), open.len() - 1);

    timeout(Duration::from_secs(1), scheduling.changed()).await??;
    assert!(scheduling.refresh()? > through);
    assert!(ids(&scheduling).contains(&b.id));
    // Nothing new was written, so nothing wakes the next pass.
    assert!(
        timeout(Duration::from_millis(20), scheduling.changed())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn changing_an_idle_segment_uses_new_settings_and_only_committed_text() -> Result<()> {
    use dialog_events::Setting;
    let a = openai::Server::start().await;
    let b = openai::Server::with_model("other-model").await;
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("db");
    let dialog = {
        let store = MachineStore::open(&path)?;
        let (agents, providers) = registries(&store);
        providers.add("a", ProviderConfig::Fixture(a.port))?;
        providers.add("b", ProviderConfig::Fixture(b.port))?;
        agents.add("test", "a", "private instructions A")?;
        let dialog = create(&store)?;
        agents.configure("test", Setting::Model(Some("future".into())))?;
        agents.configure("test", Setting::Instructions("future agent".into()))?;
        send(&store, dialog, "one")?;
        assert!(
            agents
                .configure_segment(dialog, Setting::Profile("b".into()))
                .is_err()
        );
        drain(&store).await?;
        assert_eq!(a.requests().len(), 1);
        assert!(
            a.requests()[0]["input"][0]["content"]
                .as_str()
                .unwrap()
                .contains("private instructions A")
        );
        agents.configure_segment(dialog, Setting::Profile("b".into()))?;
        agents.configure_segment(dialog, Setting::Model(Some("other-model".into())))?;
        agents.configure_segment(dialog, Setting::Instructions("B".into()))?;
        dialog
    };
    let store = MachineStore::open(&path)?;
    let agents = AgentRegistry::open(store.clone());
    let default = agents.get("test")?;
    assert_eq!(default.auth_profile_id, "a");
    assert_eq!(default.model.as_deref(), Some("future"));
    assert_eq!(default.instructions, "future agent");
    send(&store, dialog, "two")?;
    drain(&store).await?;
    assert_eq!(a.requests().len(), 1);
    let requests = b.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].get("previous_response_id").is_none());
    assert_eq!(requests[0]["model"], "other-model");
    assert_eq!(
        requests[0]["input"],
        json!([
            {"role":"user","content":"one"},
            {"role":"assistant","content":"привет"},
            {"role":"user","content":"Agent instructions: B\n\nCurrent message: two"}
        ])
    );
    Ok(())
}

mod rows;

use super::*;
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

#[tokio::test]
async fn older_database_keeps_history_after_upgrade() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = MachineStore::open(&temp.path().join("db"))?;
    let server = openai::Server::start().await;
    let (agents, providers) = registries(&store);
    providers.add("local", ProviderConfig::Fixture(server.port))?;
    agents.add("test", "local", "")?;
    let id = create(&store)?;
    let seg = store.projections().dialog(id)?.segment.unwrap();
    let first = Uuid::new_v4();
    let input = store.append(id, Event::Message(first, "old question".into()))?;
    for legacy in [
        json!({"Dispatched":{"segment":seg.id,"native":"old-native","inputs":[input],"summary_for":null,"first":first}}),
        json!({"Answer":{"text":"old answer","cursor":"old-cursor"}}),
    ] {
        store.db().execute(
            "INSERT INTO events(dialog,payload,event_id,created_at) VALUES(?,?,?,0)",
            [
                id.to_string(),
                legacy.to_string(),
                Uuid::new_v4().to_string(),
            ],
        )?;
    }
    // The old writer did not know about the projection cursor.
    drop((agents, providers, store));
    let store = MachineStore::open(&temp.path().join("db"))?;
    send(&store, id, "next")?;
    drain(&store).await?;
    assert_eq!(server.requests().len(), 1);
    assert_eq!(
        server.requests()[0]["input"][1],
        json!({"role":"assistant","content":"old answer"})
    );
    let public = store.journal().since(input + 2)?;
    assert!(
        public
            .iter()
            .any(|r| matches!(r.envelope.event, Event::AnswerStarted { .. }))
    );
    for r in public {
        let value = serde_json::to_string(&r.envelope.event)?;
        for key in ["native", "cursor", "first", "summary_for", "inputs"] {
            assert!(!value.contains(key), "{value}");
        }
    }
    Ok(())
}

#[test]
fn arrival_during_selection_does_not_expand_the_started_batch() -> Result<()> {
    use crate::projection::Projection;
    use crate::store::Record;
    let mut p = Projection::default();
    let dialog = Uuid::new_v4();
    let id = Uuid::new_v4();
    let first = Uuid::new_v4();
    let later = Uuid::new_v4();
    for (seq, event) in [
        Event::Created(Segment {
            id,
            agent: "a".into(),
        }),
        Event::Message(first, "first".into()),
        Event::Message(later, "second".into()),
        Event::AnswerStarted {
            segment: id,
            messages: vec![first],
        },
        Event::Answer { text: "ok".into() },
    ]
    .into_iter()
    .enumerate()
    {
        p.apply(Record {
            seq: seq as i64 + 1,
            envelope: crate::Envelope {
                id: Uuid::new_v4(),
                owner_machine: Uuid::new_v4(),
                recipients: Default::default(),
                created_at: 0,
                caused_by: None,
                dialog,
                event,
            },
        })?;
    }
    assert_eq!(p.pending().count(), 1);
    let pending = p.message_batch(&[later])?;
    assert_eq!(pending.inputs, [3]);
    Ok(())
}

#[test]
fn old_provider_registrations_select_the_same_websocket_driver() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("db");
    let mut db = rusqlite::Connection::open(&path)?;
    crate::schema::init(&mut db)?;
    for (id, config) in [
        ("legacy", json!("OpenAi")),
        ("default", json!({"WebSocket":{"account":null}})),
        ("named", json!({"WebSocket":{"profile":"second"}})),
    ] {
        db.execute(
            "INSERT INTO providers VALUES (?,?)",
            [id, &config.to_string()],
        )?;
        db.execute(
            "INSERT INTO agents(id,provider,instructions) VALUES(?,?,'')",
            [id, id],
        )?;
    }
    drop(db);
    for _ in 0..2 {
        let store = MachineStore::open(&path)?;
        let registry = ProviderRegistry::open(store.clone());
        let agents = AgentRegistry::open(store.clone());
        assert_eq!(store.projections().auth_profiles()?.len(), 2);
        assert_eq!(registry.id("legacy")?, registry.id("default")?);
        assert_eq!(
            agents.get("default")?.auth_profile_id,
            agents.get("legacy")?.auth_profile_id
        );
        assert_eq!(
            registry.get("default")?,
            AuthProfile::OpenAi { account: None }
        );
        assert_eq!(
            registry.get("named")?,
            AuthProfile::OpenAi {
                account: Some("second".into())
            }
        );
        assert_eq!(store.journal().since(0)?.len(), 3);
    }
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
fn legacy_summary_moves_to_private_storage_and_ids_survive_reopen() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let id = Uuid::new_v4();
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let msg = Uuid::new_v4();
    {
        let db = rusqlite::Connection::open(&path)?;
        db.execute_batch("CREATE TABLE events(seq INTEGER PRIMARY KEY,dialog TEXT NOT NULL,payload TEXT NOT NULL);
          CREATE TABLE driver_checkpoints(seq INTEGER PRIMARY KEY REFERENCES events(seq),payload TEXT NOT NULL);")?;
        for event in [
            json!({"Created":{"id":a,"agent":"writer"}}),
            json!({"Message":[msg,"q"]}),
            json!({"AnswerStarted":{"segment":a,"messages":[msg]}}),
            json!({"Answer":{"text":"a"}}),
            json!({"Switch":{"id":b,"agent":"reviewer"}}),
            json!({"SummaryStarted":{"segment":a,"covers_up_to":4}}),
            json!({"Summary":{"text":"private summary","covers_up_to":4}}),
            json!({"ProviderFailed":{"provider":"local","error":{"Other":"private details"},"retry_at":null}}),
        ] {
            db.execute(
                "INSERT INTO events(dialog,payload) VALUES(?,?)",
                [id.to_string(), event.to_string()],
            )?;
        }
        db.execute("INSERT INTO driver_checkpoints VALUES(4,'saved')", [])?;
    }
    let store = MachineStore::open(&path)?;
    let records = store.journal().since(0)?;
    assert!(
        records
            .iter()
            .all(|r| r.envelope.created_at == 0 && r.envelope.caused_by.is_none())
    );
    assert!(
        matches!(records[5].envelope.event,Event::SummaryStarted{covers_up_to,..} if covers_up_to==records[3].envelope.id)
    );
    assert!(
        matches!(records[6].envelope.event,Event::SummaryFinished{covers_up_to} if covers_up_to==records[3].envelope.id)
    );
    assert_eq!(
        store.journal().summary(records[6].envelope.id)?,
        "private summary"
    );
    assert_eq!(store.journal().checkpoint(id, 4)?, "saved");
    let ids: Vec<_> = records.iter().map(|r| r.envelope.id).collect();
    let mut p = projection::Projection::default();
    for r in records {
        assert!(!serde_json::to_string(&r.envelope.event)?.contains("private"));
        p.apply(r)?;
    }
    assert_eq!(p.segment.unwrap().id, b);
    drop(store);
    let store = MachineStore::open(&path)?;
    assert_eq!(
        ids,
        store
            .journal()
            .since(0)?
            .iter()
            .map(|r| r.envelope.id)
            .collect::<Vec<_>>()
    );
    assert_eq!(store.journal().summary(ids[6])?, "private summary");
    Ok(())
}

#[test]
fn invalid_legacy_summary_aborts_schema_upgrade() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch(
        "CREATE TABLE events(seq INTEGER PRIMARY KEY, dialog TEXT NOT NULL,payload TEXT NOT NULL);",
    )?;
    let payload = json!({"Summary":{"text":"private","covers_up_to":99}}).to_string();
    db.execute(
        "INSERT INTO events VALUES(1,?,?)",
        [Uuid::new_v4().to_string(), payload.clone()],
    )?;
    drop(db);
    assert!(MachineStore::open(&path).is_err());
    let db = rusqlite::Connection::open(&path)?;
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM pragma_table_info('events')",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        3
    );
    assert_eq!(
        db.query_row("SELECT payload FROM events", [], |r| r.get::<_, String>(0))?,
        payload
    );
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
        event: Event::Failed("internal".into()),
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
    let mut projection = projection::Projection::default();
    for r in store.journal().since(0)? {
        projection.apply(r)?;
    }
    let (_, start) = store.commit(
        id,
        Event::AnswerStarted {
            segment: projection.segment.unwrap().id,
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
        "CREATE TRIGGER fail_progress BEFORE UPDATE ON projection_progress
         BEGIN SELECT RAISE(ABORT, 'projection write failed'); END;",
    )?;
    let error = send(&store, id, "rolled back").unwrap_err();
    assert!(error.to_string().contains("projection write failed"));
    assert!(!changes.has_changed()?);
    assert!(store.journal().since(before)?.is_empty());
    {
        let state = store.projections().dialog(id)?;
        let db = store.db();
        assert_eq!(state.pending().count(), 0);
        let positions: (i64, i64, bool) = db.query_row(
            "SELECT seq,updated_seq,has_work FROM projection_progress,dialog_states",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(positions, (before, before, false));
        db.execute_batch("DROP TRIGGER fail_progress")?;
    }
    send(&store, id, "retry")?;
    assert!(changes.has_changed()?);
    assert_eq!(store.projections().dialog(id)?.pending().count(), 1);
    Ok(())
}

#[test]
fn sqlite_matches_replay_through_batches_switches_and_rebuild() -> Result<()> {
    use crate::projection::Projection;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let store = MachineStore::open(&path)?;
    let (agents, providers) = registries(&store);
    providers.add("local", ProviderConfig::OpenAi { account: None })?;
    agents.add("test", "local", "")?;
    let id = create(&store)?;
    let mut reference = Projection::default();
    let mut seq = 0;
    let mut check = |store: &MachineStore| -> Result<()> {
        for r in store.journal().since(seq)? {
            seq = r.seq;
            reference.apply(r)?;
        }
        let p = store.projections().dialog(id)?;
        assert_eq!(serde_json::to_value(&p)?, serde_json::to_value(&reference)?);
        let queue = |p: &Projection| {
            p.pending()
                .map(|q| (q.seq, q.id, serde_json::to_string(&q.command).unwrap()))
                .collect::<Vec<_>>()
        };
        assert_eq!(queue(&p), queue(&reference));
        Ok(())
    };
    check(&store)?;
    let segment = store.projections().dialog(id)?.segment.unwrap().id;
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let later = Uuid::new_v4();
    for (mid, text) in [(a, "one"), (b, "two"), (later, "three")] {
        store.append(id, Event::Message(mid, text.into()))?;
        check(&store)?;
    }
    let (_, start) = store.commit(
        id,
        Event::AnswerStarted {
            segment,
            messages: vec![a, b],
        }
        .into(),
    )?;
    check(&store)?;
    let (_, answer) = store.commit(
        id,
        store::Entry::from(Event::Answer {
            text: "done".into(),
        })
        .caused_by(start),
    )?;
    check(&store)?;
    let p = store.projections().dialog(id)?;
    assert_eq!(
        store.projections().history(id, &p)?,
        vec![(vec!["one".to_owned(), "two".to_owned()], "done".to_owned())]
    );
    assert_eq!(
        store
            .journal()
            .messages(id, &p.message_batch(&[later])?.inputs)?[0]
            .text,
        "three"
    );
    store.commit(
        id,
        Event::AnswerStarted {
            segment,
            messages: vec![later],
        }
        .into(),
    )?;
    check(&store)?;
    store.commit(id, Event::Cancelled.into())?;
    check(&store)?;
    let next = Segment {
        id: Uuid::new_v4(),
        agent: "test".into(),
    };
    store.append(id, Event::Switch(next.clone()))?;
    check(&store)?;
    store.commit(
        id,
        Event::SummaryStarted {
            segment,
            covers_up_to: answer,
        }
        .into(),
    )?;
    check(&store)?;
    store.commit(
        id,
        store::Entry {
            summary: Some("private".into()),
            ..Event::SummaryFinished {
                covers_up_to: answer,
            }
            .into()
        },
    )?;
    check(&store)?;
    send(&store, id, "waiting")?;
    check(&store)?;
    store
        .db()
        .execute("UPDATE projection_progress SET version=0", [])?;
    drop((agents, providers, store));
    let store = MachineStore::open(&path)?;
    check(&store)?;
    let p = store.projections().dialog(id)?;
    assert_eq!(p.segment.as_ref().unwrap().id, next.id);
    assert_eq!(store.journal().summary(p.summary.unwrap())?, "private");
    assert!(store.projections().history(id, &p)?.is_empty());
    assert_eq!(p.pending().count(), 1);
    Ok(())
}

#[test]
fn rebuild_resumes_at_last_committed_page_and_skips_idle_history() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let id = {
        let store = MachineStore::open(&path)?;
        let (agents, providers) = registries(&store);
        providers.add("local", ProviderConfig::OpenAi { account: None })?;
        agents.add("test", "local", "")?;
        let id = create(&store)?;
        for _ in 0..254 {
            store.append(id, Event::Retry)?;
        }
        id
    };
    // Simulate an old writer, including one record that will abort page two.
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch("DROP TABLE projection_progress")?;
    let insert = |payload: &str| -> Result<()> {
        db.execute(
            "INSERT INTO events(dialog,payload,event_id,created_at) VALUES(?,?,?,0)",
            [
                id.to_string(),
                payload.to_string(),
                Uuid::new_v4().to_string(),
            ],
        )?;
        Ok(())
    };
    insert(&serde_json::to_string(&Event::Message(
        Uuid::new_v4(),
        "queued".into(),
    ))?)?;
    insert("invalid")?;
    drop(db);
    assert!(MachineStore::open(&path).is_err());
    let db = rusqlite::Connection::open(&path)?;
    let progress: i64 = db.query_row("SELECT seq FROM projection_progress", [], |r| r.get(0))?;
    assert_eq!(progress, 256);
    // Poison a covered record to detect any replay of page one, including on a clean restart.
    db.execute("UPDATE events SET payload='invalid' WHERE seq=2", [])?;
    db.execute(
        "UPDATE events SET payload=? WHERE seq=258",
        [serde_json::to_string(&Event::Retry)?],
    )?;
    drop(db);
    let store = MachineStore::open(&path)?;
    let p = store.projections().dialog(id)?;
    assert_eq!(p.pending().count(), 1);
    // Never dispatch the fixture's queued input to the real provider.
    store.commit(
        id,
        Event::ProviderFailed {
            provider: "local".into(),
            error: ProviderError::AuthenticationRequired,
            retry_at: None,
        }
        .into(),
    )?;
    drop(store);
    let store = MachineStore::open(&path)?;
    let mut projections = scheduling::SchedulingState::new(&store);
    let last_seq = *store.subscribe().borrow();
    let state = projections.update(scheduling::Input::JournalChanged { last_seq }, |_, _| false)?;
    assert!(state.dialogs[0].state.provider_paused);
    assert!(decide::decide(state).is_empty());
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
async fn scheduling_drains_pages_and_rechecks_writes_during_a_scan() -> Result<()> {
    use crate::scheduling::{Input, SchedulingState};
    let dir = tempfile::tempdir()?;
    let store = MachineStore::open(&dir.path().join("db"))?;
    let (agents, providers) = registries(&store);
    providers.add("local", ProviderConfig::OpenAi { account: None })?;
    agents.add("test", "local", "")?;
    let mut ids = Vec::new();
    // All candidate rows become dirty at the same
    // revision when the provider is resumed.
    for _ in 0..132 {
        let id = create(&store)?;
        send(&store, id, "queued")?;
        ids.push(id);
    }
    store.commit(
        ids[0],
        Event::ProviderFailed {
            provider: "local".into(),
            error: ProviderError::Unavailable,
            retry_at: None,
        }
        .into(),
    )?;
    let mut p = SchedulingState::new(&store);
    let mut startup = Vec::new();
    while p.applied_through().is_none() {
        let last_seq = timeout(Duration::from_secs(1), p.changed()).await??;
        let state = p.update(Input::JournalChanged { last_seq }, |_, _| false)?;
        startup.extend(state.dialogs.iter().map(|d| d.id));
        assert!(decide::decide(state).is_empty());
    }
    assert_eq!(startup, ids);
    let resume = store.append(Uuid::nil(), Event::ResumeProvider("local".into()))?;
    let mut visited = Vec::new();
    let mut after = resume;
    while p.applied_through() != Some(after) {
        let last_seq = timeout(Duration::from_secs(1), p.changed()).await??;
        let state = p.update(Input::JournalChanged { last_seq }, |_, _| false)?;
        if visited.is_empty() {
            let id = state.dialogs[0].id;
            after = store.append(id, Event::Message(Uuid::new_v4(), "late".into()))?;
        }
        visited.extend(state.dialogs.iter().map(|d| d.id));
    }
    assert_eq!(visited.len(), ids.len() + 1);
    assert_eq!(visited.first(), visited.last());
    visited.sort();
    visited.dedup();
    ids.sort();
    assert_eq!(visited, ids);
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

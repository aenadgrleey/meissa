use super::*;
use tokio::time::{Duration, timeout};

fn create(store: &DialogStore) -> Result<Uuid> {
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
fn send(store: &DialogStore, id: Uuid, text: &str) -> Result<()> {
    store.append(id, Event::Message(Uuid::new_v4(), text.into()))?;
    Ok(())
}
fn setup(store: &DialogStore) -> DialogOrchestrator {
    DialogOrchestrator {
        store: store.clone(),
        agents: AgentRegistry::open(store.clone()),
        providers: ProviderRegistry::open(store.clone()),
    }
}
async fn drain(store: &DialogStore) -> Result<()> {
    let shutdown = CancellationToken::new();
    shutdown.cancel();
    timeout(Duration::from_secs(10), setup(store).run(shutdown)).await?
}
#[tokio::test]
async fn openai_rebuilds_text_context_across_restarts() -> Result<()> {
    let server = openai::Server::start().await;
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("lab.db");
    let id = {
        let store = DialogStore::open(&path)?;
        assert!(DialogStore::open(&path).is_err());
        let s = setup(&store);
        assert!(s.agents.list()?.is_empty());
        assert!(s.agents.add("test", "unknown", "").is_err());
        s.providers
            .add("local", ProviderConfig::Fixture(server.port))?;
        s.agents.add("test", "local", "")?;
        let id = create(&store)?;
        send(&store, id, "first")?;
        drain(&store).await?;
        id
    };
    let store = DialogStore::open(&path)?;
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
            .since(0)?
            .iter()
            .filter(|r| matches!(r.event, Event::Answer { .. }))
            .count(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn busy_dialog_batches_three_inputs_and_does_not_block_another() -> Result<()> {
    let server = openai::Server::start().await;
    let temp = tempfile::tempdir()?;
    let store = DialogStore::open(&temp.path().join("lab.db"))?;
    let s = setup(&store);
    s.providers
        .add("local", ProviderConfig::Fixture(server.port))?;
    s.agents.add("test", "local", "")?;
    let first = create(&store)?;
    let second = create(&store)?;
    let mut deltas = store.deltas.subscribe();
    let shutdown = CancellationToken::new();
    let task = tokio::spawn(s.run(shutdown.clone()));
    send(&store, first, "stall")?;
    assert_eq!(
        timeout(Duration::from_secs(5), deltas.recv()).await??.0,
        first
    );
    for text in ["B", "C", "D"] {
        send(&store, first, text)?;
    }
    send(&store, second, "independent")?;
    assert_eq!(
        timeout(Duration::from_secs(5), deltas.recv()).await??.0,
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
    assert!(
        store
            .since(0)?
            .iter()
            .any(|r| matches!(r.event, Event::Cancelled))
    );
    Ok(())
}

use dialog_segment::ProviderError;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_async, tungstenite::Message as Frame};

#[tokio::test]
async fn subscription_limit_pauses_only_this_instance_and_survives_restart() -> Result<()> {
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
        let store = DialogStore::open(&path)?;
        let s = setup(&store);
        s.providers.add("main", ProviderConfig::Fixture(port))?;
        s.providers
            .add("other", ProviderConfig::Fixture(good.port))?;
        s.agents.add("test", "main", "")?;
        s.agents.add("independent", "other", "")?;
        first = create(&store)?;
        send(&store, first, "first")?;
        drain(&store).await?;
        let events = store.since(0)?;
        assert!(matches!(
            &events.last().unwrap().event,
            Event::ProviderFailed {
                error: ProviderError::UsageLimitReached { resets_at: None },
                retry_at: None,
                ..
            }
        ));
        assert!(!serde_json::to_string(&events.last().unwrap().event)?.contains("private"));
    }
    let store = DialogStore::open(&path)?;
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
            .since(0)?
            .iter()
            .filter(|r| matches!(r.event, Event::AnswerStarted { .. }))
            .count(),
        2
    );
    store.append(Uuid::nil(), Event::ResumeProvider("main".into()))?;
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
            .since(0)?
            .iter()
            .filter(|r| matches!(r.event, Event::Answer { .. }))
            .count(),
        3
    );
    Ok(())
}

#[tokio::test]
async fn unconfirmed_delivery_never_replays_on_retry() -> Result<()> {
    let server = openai::Server::start().await;
    let tmp = tempfile::tempdir()?;
    let store = DialogStore::open(&tmp.path().join("db"))?;
    let s = setup(&store);
    s.providers
        .add("local", ProviderConfig::Fixture(server.port))?;
    s.agents.add("test", "local", "")?;
    let id = create(&store)?;
    send(&store, id, "truncated")?;
    drain(&store).await?;
    assert!(matches!(
        store.since(0)?.last().unwrap().event,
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
        store.since(0)?.last().unwrap().event,
        Event::Uncertain(_)
    ));
    Ok(())
}

#[test]
fn automatic_resume_requires_a_future_deadline() {
    use ProviderError::*;
    let pause = |error| {
        let mut p = policy::Pauses::default();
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
        Some(999)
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
    let store = DialogStore::open(&temp.path().join("db"))?;
    let s = setup(&store);
    s.providers.add("local", ProviderConfig::Fixture(port))?;
    s.agents.add("test", "local", "")?;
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
    let orchestrator = tokio::spawn(s.run(shutdown.clone()));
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
                    .since(start)?
                    .iter()
                    .any(|r| matches!(r.event, Event::Answer { .. }))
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
    let store = DialogStore::open(&temp.path().join("db"))?;
    let changes = store.subscribe();
    store.db().execute_batch("CREATE TRIGGER interrupt_checkpoint BEFORE INSERT ON driver_checkpoints BEGIN SELECT RAISE(ABORT,'disk failure'); END;")?;
    let id = Uuid::new_v4();
    let event = Event::AnswerStarted {
        segment: Uuid::new_v4(),
        messages: vec![Uuid::new_v4()],
    };
    assert!(store.commit(id, event, Some("opaque".into())).is_err());
    assert!(store.since(0)?.is_empty());
    assert!(!changes.has_changed()?);
    Ok(())
}

#[tokio::test]
async fn older_database_keeps_history_after_upgrade() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = DialogStore::open(&temp.path().join("db"))?;
    let server = openai::Server::start().await;
    let s = setup(&store);
    s.providers
        .add("local", ProviderConfig::Fixture(server.port))?;
    s.agents.add("test", "local", "")?;
    let id = create(&store)?;
    let Event::Created(seg) = store.since(0)?.remove(0).event else {
        unreachable!()
    };
    let first = Uuid::new_v4();
    let input = store.append(id, Event::Message(first, "old question".into()))?;
    for legacy in [
        json!({"Dispatched":{"segment":seg.id,"native":"old-native","inputs":[input],"summary_for":null,"first":first}}),
        json!({"Answer":{"text":"old answer","cursor":"old-cursor"}}),
    ] {
        store.db().execute(
            "INSERT INTO events(dialog,payload) VALUES(?,?)",
            [id.to_string(), legacy.to_string()],
        )?;
    }
    send(&store, id, "next")?;
    drain(&store).await?;
    assert_eq!(server.requests().len(), 1);
    assert_eq!(
        server.requests()[0]["input"][1],
        json!({"role":"assistant","content":"old answer"})
    );
    let public = store.since(input + 2)?;
    assert!(
        public
            .iter()
            .any(|r| matches!(r.event, Event::AnswerStarted { .. }))
    );
    for r in public {
        let value = serde_json::to_string(&r.event)?;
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
            dialog,
            seq: seq as i64 + 1,
            event,
        })?;
    }
    let pending = p.select_batch().unwrap();
    assert_eq!(pending.messages.len(), 1);
    assert_eq!(pending.messages[0].id, later);
    Ok(())
}

#[test]
fn old_provider_registrations_select_the_same_websocket_driver() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = DialogStore::open(&temp.path().join("db"))?;
    let registry = ProviderRegistry::open(store.clone());
    for (id, config, expected) in [
        ("legacy", json!("OpenAi"), None),
        ("default", json!({"WebSocket":{"account":null}}), None),
        (
            "named",
            json!({"WebSocket":{"profile":"second"}}),
            Some("second"),
        ),
    ] {
        store.db().execute(
            "INSERT INTO providers VALUES (?,?)",
            [id, &config.to_string()],
        )?;
        let ProviderConfig::OpenAi { account } = registry.get(id)? else {
            panic!("Expected OpenAI")
        };
        assert_eq!(account.as_deref(), expected);
    }
    Ok(())
}

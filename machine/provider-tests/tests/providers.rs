#[path = "support/recovery.rs"]
mod recovery;
mod support;
use agent_session::{AgentSession, Cursor, Event, Message};
use anyhow::Result;
use support::{Claude, Resume, next, openai::Server};

// Contract tests know only the public session API. Each factory retains its own
// fake transport until the test completes, including across resubscriptions.
async fn openai_session() -> Result<(Server, Box<dyn AgentSession>)> {
    let server = Server::start().await;
    let session = session_openai::connect_local(server.port).await?;
    Ok((server, session))
}

async fn claude_session() -> Result<(Claude, Box<dyn AgentSession>)> {
    let fake = Claude::start().await?;
    let session = session_claude::connect_with_binary(fake.launcher());
    Ok((fake, session))
}

async fn exchange(
    session: &dyn AgentSession,
    stream: &mut agent_session::EventStream,
    message: Message,
    expected: &str,
) -> Result<Cursor> {
    session.send(vec![message.clone()]).await?;
    let started = next(stream).await?;
    assert_eq!(started.event, Event::Started);
    assert!(started.cursor.is_none());
    let accepted = next(stream).await?;
    assert_eq!(accepted.event, Event::Accepted(message));
    assert!(accepted.cursor.is_some());
    let mut text = String::new();
    let answer = loop {
        let r = next(stream).await?;
        if let Event::TextDelta(part) = r.event {
            assert!(r.cursor.is_none());
            text.push_str(&part);
        } else {
            break r;
        }
    };
    assert_eq!(text, expected, "{:?}", answer.event);
    assert_eq!(answer.event, Event::Answer(expected.into()));
    assert_eq!(next(stream).await?.event, Event::Finished);
    Ok(answer.cursor.unwrap())
}

macro_rules! contract {
    ($name:ident,$factory:ident) => {
        mod $name {
            use super::*;
            #[tokio::test]
            async fn repeated_ids_are_rejected_before_dispatch() -> Result<()> {
                let (_fake, s) = $factory().await?;
                let mut live = s.subscribe(None)?;
                let msg = Message::new("first");
                assert!(s.send(vec![msg.clone(), msg.clone()]).await.is_err());
                assert!(live.try_recv().is_err());
                exchange(&*s, &mut live, msg.clone(), "привет").await?;
                assert!(s.send(vec![Message::new("next"), msg]).await.is_err());
                assert!(live.try_recv().is_err());
                Ok(())
            }

            #[tokio::test]
            async fn history_and_live_are_one_ordered_stream() -> Result<()> {
                let (_fake, s) = $factory().await?;
                assert!(s.send(vec![]).await.is_err());
                assert!(s.send(vec![Message::new("  ")]).await.is_err());
                assert!(
                    s.subscribe(Some(Cursor::from_saved("invalid".into())))
                        .is_err()
                );
                let mut live = s.subscribe(None)?;
                let first = Message::new("first");
                let checkpoint = exchange(&*s, &mut live, first.clone(), "привет").await?;
                assert!(s.send(vec![first]).await.is_err());
                let second = Message::new("second");
                let end = exchange(&*s, &mut live, second.clone(), "again").await?;
                let mut replay = s.subscribe(Some(checkpoint))?;
                assert_eq!(next(&mut replay).await?.event, Event::Accepted(second));
                let answer = next(&mut replay).await?;
                assert_eq!(answer.cursor, Some(end));
                assert_eq!(answer.event, Event::Answer("again".into()));
                assert!(replay.try_recv().is_err());
                exchange(&*s, &mut replay, Message::new("third"), "привет").await?;
                Ok(())
            }

            #[tokio::test]
            async fn cancel_after_first_delta_rejects_overlap() -> Result<()> {
                let (_fake, s) = $factory().await?;
                let mut events = s.subscribe(None)?;
                s.send(vec![Message::new("stall")]).await?;
                assert_eq!(next(&mut events).await?.event, Event::Started);
                assert!(matches!(next(&mut events).await?.event, Event::Accepted(_)));
                assert!(matches!(
                    next(&mut events).await?.event,
                    Event::TextDelta(_)
                ));
                assert!(s.send(vec![Message::new("overlap")]).await.is_err());
                s.cancel().await?;
                assert_eq!(next(&mut events).await?.event, Event::Cancelled);
                s.cancel().await?;
                let mut history = s.subscribe(None)?;
                assert!(matches!(history.try_recv()?.event, Event::Accepted(_)));
                assert!(history.try_recv().is_err());
                Ok(())
            }

            #[tokio::test]
            async fn failed_streams_never_commit_partial_answers() -> Result<()> {
                for scenario in ["truncated", "failed", "malformed"] {
                    let (_fake, s) = $factory().await?;
                    let mut live = s.subscribe(None)?;
                    s.send(vec![Message::new(scenario)]).await?;
                    assert_eq!(next(&mut live).await?.event, Event::Started);
                    assert!(matches!(next(&mut live).await?.event, Event::Accepted(_)));
                    assert!(matches!(next(&mut live).await?.event, Event::TextDelta(_)));
                    let Event::Failed(error) = next(&mut live).await?.event else {
                        panic!("Expected failure: {scenario}")
                    };
                    assert!(!error.contains("private failure detail"));
                    let mut replay = s.subscribe(None)?;
                    assert!(matches!(replay.try_recv()?.event, Event::Accepted(_)));
                    assert!(replay.try_recv().is_err());
                }
                Ok(())
            }
        }
    };
}
contract!(openai, openai_session);
contract!(claude, claude_session);

#[tokio::test]
async fn openai_excludes_failed_turn_and_preserves_batch_order() -> Result<()> {
    let (server, s) = openai_session().await?;
    let mut events = s.subscribe(None)?;
    s.send(vec![Message::new("http-error")]).await?;
    assert_eq!(next(&mut events).await?.event, Event::Started);
    assert!(matches!(next(&mut events).await?.event, Event::Accepted(_)));
    let Event::Failed(error) = next(&mut events).await?.event else {
        panic!("Expected HTTP failure")
    };
    assert!(error.contains("429") && !error.contains("private failure detail"));
    let batch = vec![Message::new("a"), Message::new("b"), Message::new("c")];
    s.send(batch.clone()).await?;
    assert_eq!(next(&mut events).await?.event, Event::Started);
    for item in batch {
        assert_eq!(next(&mut events).await?.event, Event::Accepted(item));
    }
    while let Event::TextDelta(_) = next(&mut events).await?.event {}
    assert_eq!(next(&mut events).await?.event, Event::Finished);
    let _replay = s.subscribe(None)?;
    let sent = server.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        sent[1]["input"],
        serde_json::json!([{"role":"user","content":"a"},{"role":"user","content":"b"},{"role":"user","content":"c"}])
    );
    Ok(())
}

#[tokio::test]
async fn claude_joins_a_batch_once_and_rejects_reused_member_ids() -> Result<()> {
    let (fake, s) = claude_session().await?;
    let mut events = s.subscribe(None)?;
    let first = Message::new("one");
    let second = Message::new("two");
    s.send(vec![first.clone(), second.clone(), Message::new("three")])
        .await?;
    assert_eq!(next(&mut events).await?.event, Event::Started);
    let joined = Message {
        id: first.id,
        text: "one\n\ntwo\n\nthree".into(),
    };
    assert_eq!(
        next(&mut events).await?.event,
        Event::Accepted(joined.clone())
    );
    assert!(matches!(
        next(&mut events).await?.event,
        Event::TextDelta(_)
    ));
    assert!(matches!(
        next(&mut events).await?.event,
        Event::TextDelta(_)
    ));
    assert_eq!(
        next(&mut events).await?.event,
        Event::Answer("привет".into())
    );
    assert_eq!(next(&mut events).await?.event, Event::Finished);
    assert!(s.send(vec![second]).await.is_err());
    let mut replay = fake.resume(&s.id())?.subscribe(None)?;
    assert_eq!(replay.try_recv()?.event, Event::Accepted(joined));
    Ok(())
}

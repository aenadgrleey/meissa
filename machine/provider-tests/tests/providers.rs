#[path = "support/recovery.rs"]
mod recovery;
mod support;
use anyhow::Result;
use dialog_segment::{
    Checkpoint, Cursor, DialogSegment, Event, Message, OpenSegment, OpenedSegment, Provider,
    ProviderError,
};
use support::{Claude, Resume, next, openai::Server};

fn fresh() -> OpenSegment<'static> {
    OpenSegment {
        segment_id: uuid::Uuid::new_v4(),
        checkpoint: None,
        context: Default::default(),
    }
}

fn claude_provider(fake: &Claude) -> segment_claude::Provider {
    segment_claude::Provider {
        binary: fake.launcher(),
        home: fake.path().join("profile"),
    }
}

// Each factory retains its loopback endpoint for the entire test.
async fn openai_segment() -> Result<(Server, OpenedSegment)> {
    let server = Server::start().await;
    let segment = segment_openai::Provider::loopback(server.port)
        .open(fresh())
        .await?;
    Ok((server, segment))
}

async fn claude_segment() -> Result<(Claude, OpenedSegment)> {
    let fake = Claude::start().await?;
    let segment = claude_provider(&fake).open(fresh()).await?;
    Ok((fake, segment))
}

async fn exchange(
    segment: &dyn DialogSegment,
    stream: &mut dialog_segment::EventStream,
    message: Message,
    expected: &str,
) -> Result<Cursor> {
    segment.send(vec![message.clone()]).await?;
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
                let (
                    _fake,
                    OpenedSegment {
                        segment: s,
                        events: mut live,
                    },
                ) = $factory().await?;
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
                let (
                    _fake,
                    OpenedSegment {
                        segment: s,
                        events: mut live,
                    },
                ) = $factory().await?;
                assert!(s.send(vec![]).await.is_err());
                assert!(s.send(vec![Message::new("  ")]).await.is_err());
                assert!(
                    live.seek(Some(Cursor::from_saved("invalid".into())))
                        .is_err()
                );
                let first = Message::new("first");
                let checkpoint = exchange(&*s, &mut live, first.clone(), "привет").await?;
                assert!(s.send(vec![first]).await.is_err());
                let second = Message::new("second");
                let end = exchange(&*s, &mut live, second.clone(), "again").await?;
                live.seek(Some(checkpoint))?;
                let mut replay = live;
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
                let (
                    _fake,
                    OpenedSegment {
                        segment: s,
                        mut events,
                    },
                ) = $factory().await?;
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
                events.seek(None)?;
                let mut history = events;
                assert!(matches!(history.try_recv()?.event, Event::Accepted(_)));
                assert!(history.try_recv().is_err());
                Ok(())
            }

            #[tokio::test]
            async fn failed_streams_never_commit_partial_answers() -> Result<()> {
                for scenario in ["truncated", "failed", "malformed"] {
                    let (
                        _fake,
                        OpenedSegment {
                            segment: s,
                            events: mut live,
                        },
                    ) = $factory().await?;
                    s.send(vec![Message::new(scenario)]).await?;
                    assert_eq!(next(&mut live).await?.event, Event::Started);
                    assert!(matches!(next(&mut live).await?.event, Event::Accepted(_)));
                    assert!(matches!(next(&mut live).await?.event, Event::TextDelta(_)));
                    let Event::Failed(error) = next(&mut live).await?.event else {
                        panic!("Expected failure: {scenario}")
                    };
                    assert!(!error.to_string().contains("private failure detail"));
                    live.seek(None)?;
                    let mut replay = live;
                    assert!(matches!(replay.try_recv()?.event, Event::Accepted(_)));
                    assert!(replay.try_recv().is_err());
                }
                Ok(())
            }
        }
    };
}
contract!(openai, openai_segment);
contract!(claude, claude_segment);

#[tokio::test]
async fn openai_excludes_failed_turn_and_preserves_batch_order() -> Result<()> {
    let (
        server,
        OpenedSegment {
            segment: s,
            mut events,
        },
    ) = openai_segment().await?;
    s.send(vec![Message::new("http-error")]).await?;
    assert_eq!(next(&mut events).await?.event, Event::Started);
    assert!(matches!(next(&mut events).await?.event, Event::Accepted(_)));
    let Event::Failed(error) = next(&mut events).await?.event else {
        panic!("Expected HTTP failure")
    };
    assert_eq!(error, ProviderError::RateLimited { retry_after: None });
    let batch = vec![Message::new("a"), Message::new("b"), Message::new("c")];
    s.send(batch.clone()).await?;
    assert_eq!(next(&mut events).await?.event, Event::Started);
    for item in batch {
        assert_eq!(next(&mut events).await?.event, Event::Accepted(item));
    }
    while let Event::TextDelta(_) = next(&mut events).await?.event {}
    assert_eq!(next(&mut events).await?.event, Event::Finished);
    events.seek(None)?;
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
    let (
        fake,
        OpenedSegment {
            segment: s,
            mut events,
        },
    ) = claude_segment().await?;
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
    let mut replay = fake.resume(&s.id(), None)?.events;
    assert_eq!(replay.try_recv()?.event, Event::Accepted(joined));
    Ok(())
}

#[tokio::test]
async fn openai_keeps_provider_codes_and_retry_hints_without_raw_bodies() -> Result<()> {
    use ProviderError::*;
    for (prompt, expected) in [
        (
            "quota",
            UsageLimitReached {
                resets_at: Some(1820000000),
            },
        ),
        (
            "throttle",
            RateLimited {
                retry_after: Some(7),
            },
        ),
        ("overflow", ContextOverflow),
        ("truncated", DeliveryUnknown),
        ("malformed", DeliveryUnknown),
    ] {
        let (
            _server,
            OpenedSegment {
                segment,
                mut events,
            },
        ) = openai_segment().await?;
        segment.send(vec![Message::new(prompt)]).await?;
        loop {
            match next(&mut events).await?.event {
                Event::Started | Event::Accepted(_) | Event::TextDelta(_) => {}
                event => {
                    assert_eq!(event, Event::Failed(expected), "{prompt}");
                    break;
                }
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn provider_open_queues_backfill_once_then_follows_live() -> Result<()> {
    let fake = Claude::start().await?;
    let provider: Box<dyn Provider> = Box::new(claude_provider(&fake));
    let request = fresh();
    let segment_id = request.segment_id;
    let OpenedSegment {
        segment,
        mut events,
    } = provider.open(request).await?;
    let native_id = segment.id();
    let first = Message::new("first");
    segment.send(vec![first.clone()]).await?;
    assert_eq!(next(&mut events).await?.event, Event::Started);
    let accepted = next(&mut events).await?;
    assert_eq!(accepted.event, Event::Accepted(first));
    while let Event::TextDelta(_) = next(&mut events).await?.event {}
    assert_eq!(next(&mut events).await?.event, Event::Finished);
    drop((segment, events));

    let OpenedSegment {
        segment,
        mut events,
    } = provider
        .open(OpenSegment {
            segment_id,
            checkpoint: Some(Checkpoint {
                native_id: &native_id,
                cursor: accepted.cursor.as_ref(),
                pending: true,
            }),
            context: Default::default(),
        })
        .await?;
    assert_eq!(events.try_recv()?.event, Event::Answer("привет".into()));
    assert!(events.is_empty());
    assert_eq!(fake.prompts(), ["first"]);
    exchange(&*segment, &mut events, Message::new("second"), "again").await?;
    assert_eq!(fake.prompts(), ["first", "second"]);
    Ok(())
}

#[tokio::test]
async fn openai_cannot_replay_pending_input_without_evidence() -> Result<()> {
    let server = Server::start().await;
    let provider = segment_openai::Provider::loopback(server.port);
    let result = provider
        .open(OpenSegment {
            checkpoint: Some(Checkpoint {
                native_id: "interrupted",
                cursor: None,
                pending: true,
            }),
            ..fresh()
        })
        .await;
    assert!(matches!(result, Err(ProviderError::DeliveryUnknown)));
    assert!(server.requests().is_empty());
    Ok(())
}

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
        anthropic_profile_name: None,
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
    s.send(vec![Message::new("limited")]).await?;
    assert_eq!(next(&mut events).await?.event, Event::Started);
    assert!(matches!(next(&mut events).await?.event, Event::Accepted(_)));
    let Event::Failed(error) = next(&mut events).await?.event else {
        panic!("Expected rate limit")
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

#[tokio::test]
async fn rejected_parent_rebuilds_the_exact_turn_once_before_progress() -> Result<()> {
    let (
        server,
        OpenedSegment {
            segment,
            mut events,
        },
    ) = openai_segment().await?;
    exchange(&*segment, &mut events, Message::new("first"), "привет").await?;
    exchange(
        &*segment,
        &mut events,
        Message::new("missing-parent"),
        "привет",
    )
    .await?;
    let sent = server.requests();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[1]["previous_response_id"], "resp_1");
    assert_eq!(sent[1]["input"].as_array().unwrap().len(), 1);
    assert!(sent[2].get("previous_response_id").is_none());
    assert_eq!(sent[2]["input"].as_array().unwrap().len(), 4);
    assert_eq!(sent[2]["input"][0]["content"], "first");
    assert_eq!(sent[2]["input"][1]["encrypted_content"], "opaque");
    assert_eq!(sent[2]["input"][2]["role"], "assistant");
    assert_eq!(sent[2]["input"][3]["content"], "missing-parent");
    Ok(())
}

#[tokio::test]
async fn never_retry_an_ambiguous_write_or_second_parent_rejection() -> Result<()> {
    for (scenario, count) in [("late-rejection", 2), ("reject-twice", 3), ("truncated", 2)] {
        let (
            server,
            OpenedSegment {
                segment,
                mut events,
            },
        ) = openai_segment().await?;
        exchange(&*segment, &mut events, Message::new("first"), "привет").await?;
        segment.send(vec![Message::new(scenario)]).await?;
        loop {
            match next(&mut events).await?.event {
                Event::Started | Event::Accepted(_) | Event::TextDelta(_) => {}
                Event::Failed(error) => {
                    if scenario == "truncated" {
                        assert_eq!(error, ProviderError::DeliveryUnknown);
                    }
                    break;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(server.requests().len(), count, "{scenario}");
    }
    Ok(())
}

#[tokio::test]
async fn websocket_handshake_rejection_preserves_retry_after() -> Result<()> {
    use tokio::net::TcpListener;
    use tokio_tungstenite::{
        accept_hdr_async,
        tungstenite::handshake::server::{ErrorResponse, Request, Response},
    };
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let provider = segment_openai::Provider::loopback(listener.local_addr()?.port());
    let peer = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let res = accept_hdr_async(tcp, |_: &Request, _: Response| {
            let mut rejected = ErrorResponse::new(Some("private handshake detail".into()));
            *rejected.status_mut() = 429u16.try_into().unwrap();
            rejected
                .headers_mut()
                .insert("Retry-After", "11".parse().unwrap());
            Err(rejected)
        })
        .await;
        assert!(res.is_err());
    });
    let OpenedSegment {
        segment,
        mut events,
    } = provider.open(fresh()).await?;
    segment.send(vec![Message::new("hello")]).await?;
    assert_eq!(next(&mut events).await?.event, Event::Started);
    assert!(matches!(next(&mut events).await?.event, Event::Accepted(_)));
    assert_eq!(
        next(&mut events).await?.event,
        Event::Failed(ProviderError::RateLimited {
            retry_after: Some(11)
        })
    );
    peer.await?;
    Ok(())
}

#[tokio::test]
async fn fresh_claude_segment_starts_without_the_previous_conversation() -> Result<()> {
    let server = Claude::start().await?;
    let provider = claude_provider(&server);
    let mut first = provider.open(fresh()).await?;
    exchange(
        &*first.segment,
        &mut first.events,
        Message::new("first"),
        "привет",
    )
    .await?;
    exchange(
        &*first.segment,
        &mut first.events,
        Message::new("second"),
        "again",
    )
    .await?;
    let mut next = provider.open(fresh()).await?;
    assert_ne!(first.segment.id(), next.segment.id());
    exchange(
        &*next.segment,
        &mut next.events,
        Message::new("first"),
        "привет",
    )
    .await?;
    assert_eq!(server.prompts(), ["first", "second", "first"]);
    Ok(())
}

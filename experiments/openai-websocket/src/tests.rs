use super::*;
use anyhow::bail;
use dialog_segment::EventStream;
use std::time::Duration;
use tokio::time::timeout;

async fn next(stream: &mut EventStream) -> Result<Event> {
    Ok(timeout(Duration::from_secs(130), stream.recv())
        .await?
        .context("Closed subscription")?
        .event)
}

async fn answer(stream: &mut EventStream) -> Result<String> {
    let mut deltas = String::new();
    let mut answer = None;
    loop {
        match next(stream).await? {
            Event::Started | Event::Accepted(_) => {}
            Event::TextDelta(t) => deltas.push_str(&t),
            Event::Answer(a) => answer = Some(a),
            Event::Finished => {
                ensure!(
                    !deltas.is_empty() && answer.as_ref() == Some(&deltas),
                    "Missing or mismatched deltas"
                );
                return Ok(deltas);
            }
            Event::Cancelled => bail!("Cancelled"),
            Event::Failed(e) => bail!(e),
        }
    }
}

#[tokio::test]
#[ignore = "uses the existing ChatGPT subscription"]
async fn live_recall() -> Result<()> {
    use security_framework::{os::macos::keychain::SecKeychain, passwords::get_generic_password};
    // Only prompt when explicitly requested. Avoid a second Keychain read in that case.
    let _guard = if std::env::var("MEISSA_ALLOW_KEYCHAIN_PROMPT").as_deref() == Ok("1") {
        None
    } else {
        Some(SecKeychain::disable_user_interaction()?)
    };
    if _guard.is_some() {
        get_generic_password("meissa.openai.direct", "account")
            .map_err(|err| anyhow::anyhow!("Keychain lookup failed (OSStatus {})", err.code()))?;
    }
    let provider = Transport::chatgpt("gpt-6.3-astra");
    let segment = provider.create();
    let id = segment.id();
    let mut stream = segment.lane.log.subscribe(None)?;
    let nonce = Uuid::new_v4();
    segment
        .send(vec![Message::new(format!(
            "Remember this UUID: {nonce}. Reply only READY."
        ))])
        .await?;
    ensure!(
        answer(&mut stream).await?.trim() == "READY",
        "First reply mismatch"
    );
    let (connection, stream_id) = {
        let state = segment.lane.state.lock().unwrap();
        let link = state.link.as_ref().unwrap();
        (link.connection, link.stream)
    };
    drop(segment);
    let resumed = provider.resume(&id)?;
    resumed
        .send(vec![Message::new(
            "Repeat the previous UUID exactly. No other text.",
        )])
        .await?;
    ensure!(
        answer(&mut stream).await?.trim() == nonce.to_string(),
        "Recall mismatch"
    );
    let state = resumed.lane.state.lock().unwrap();
    let link = state.link.as_ref().unwrap();
    ensure!(
        connection == link.connection && stream_id == link.stream && link.incremental,
        "Recall did not use incremental continuation"
    );
    Ok(())
}

use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async,
    tungstenite::{
        Message as Frame,
        handshake::server::{Request, Response},
    },
};
type Peer = WebSocketStream<TcpStream>;

async fn fixture() -> (Transport, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = Transport::start(
        transport::Endpoint::Local(listener.local_addr().unwrap().port()),
        "fake".into(),
    );
    (provider, listener)
}

async fn accept(listener: &TcpListener) -> Peer {
    let (tcp, _) = timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    accept_hdr_async(tcp, |req: &Request, response: Response| {
        assert_eq!(req.uri().path(), "/v1/responses");
        assert_eq!(req.headers()["Authorization"], "Bearer fixture");
        Ok(response)
    })
    .await
    .unwrap()
}

async fn request(peer: &mut Peer) -> Value {
    let frame = timeout(Duration::from_secs(3), peer.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let v: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(v["type"], "response.create");
    assert_eq!(v["model"], "fake");
    assert_eq!(v["store"], false);
    assert!(v.get("stream").is_none());
    assert!(v["stream_id"].is_string());
    v
}

async fn emit(peer: &mut Peer, request: &Value, mut event: Value) {
    event["stream_id"] = request["stream_id"].clone();
    peer.send(Frame::text(event.to_string())).await.unwrap();
}

async fn complete(peer: &mut Peer, req: &Value, id: &str, text: &str) {
    emit(
        peer,
        req,
        json!({"type":"response.output_text.delta","delta":text}),
    )
    .await;
    emit(
        peer,
        req,
        json!({"type":"response.completed","response":{"id":id,"output":[
            {"type":"reasoning","encrypted_content":"opaque","summary":[]},
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}
        ]}}),
    )
    .await;
}

#[tokio::test]
async fn resume_handle_incremental_input_and_cache_miss() -> Result<()> {
    let (provider, listener) = fixture().await;
    let s = provider.create();
    let id = s.id();
    let mut live = s.lane.log.subscribe(None)?;
    let first = Message::new("first");
    s.send(vec![first.clone()]).await?;
    let mut peer = accept(&listener).await;
    let req = request(&mut peer).await;
    assert!(req.get("previous_response_id").is_none());
    complete(&mut peer, &req, "r1", "привет").await;
    assert_eq!(answer(&mut live).await?, "привет");
    drop(s);
    let s = provider.resume(&id)?;
    let mut replay = s.lane.log.subscribe(None)?;
    let cursor = replay.try_recv()?.cursor;
    assert_eq!(
        s.lane.log.subscribe(cursor)?.try_recv()?.event,
        Event::Answer("привет".into())
    );
    assert!(s.send(vec![first]).await.is_err());
    s.send(vec![Message::new("A"), Message::new("B")]).await?;
    let next = request(&mut peer).await;
    assert_eq!(req["stream_id"], next["stream_id"]);
    assert_eq!(next["previous_response_id"], "r1");
    assert_eq!(
        next["input"],
        json!([{"role":"user","content":"A"},{"role":"user","content":"B"}])
    );
    emit(
        &mut peer,
        &next,
        json!({"type":"error","error":{"code":"previous_response_not_found"}}),
    )
    .await;
    let full = request(&mut peer).await;
    assert!(full.get("previous_response_id").is_none());
    assert_eq!(full["input"].as_array().unwrap().len(), 5);
    assert_eq!(full["input"][0]["content"], "first");
    assert_eq!(full["input"][1]["encrypted_content"], "opaque");
    assert_eq!(full["input"][2]["role"], "assistant");
    assert_eq!(full["input"][3]["content"], "A");
    assert_eq!(full["input"][4]["content"], "B");
    complete(&mut peer, &full, "r2", "ok").await;
    assert_eq!(answer(&mut live).await?, "ok");
    Ok(())
}

#[tokio::test]
async fn interleaved_streams_cancel_and_late_output() -> Result<()> {
    let (provider, listener) = fixture().await;
    let a = provider.create();
    let b = provider.create();
    let mut sa = a.lane.log.subscribe(None)?;
    let mut sb = b.lane.log.subscribe(None)?;
    a.send(vec![Message::new("a")]).await?;
    assert!(a.send(vec![Message::new("overlap")]).await.is_err());
    b.send(vec![Message::new("b")]).await?;
    let mut peer = accept(&listener).await;
    let ra = request(&mut peer).await;
    let rb = request(&mut peer).await;
    assert_ne!(ra["stream_id"], rb["stream_id"]);
    emit(
        &mut peer,
        &ra,
        json!({"type":"response.output_text.delta","delta":"a1"}),
    )
    .await;
    assert_eq!(next(&mut sa).await?, Event::Started);
    assert!(matches!(next(&mut sa).await?, Event::Accepted(_)));
    assert_eq!(next(&mut sa).await?, Event::TextDelta("a1".into()));
    a.cancel().await?;
    assert_eq!(next(&mut sa).await?, Event::Cancelled);
    a.send(vec![Message::new("fresh")]).await?;
    let fresh = request(&mut peer).await;
    assert_ne!(fresh["stream_id"], ra["stream_id"]);
    complete(&mut peer, &ra, "old", "late").await;
    complete(&mut peer, &rb, "rb", "b1").await;
    complete(&mut peer, &fresh, "ra", "fresh").await;
    assert_eq!(answer(&mut sb).await?, "b1");
    assert_eq!(answer(&mut sa).await?, "fresh");
    Ok(())
}

#[tokio::test]
async fn ambiguous_disconnect_never_resends_and_next_turn_rebuilds() -> Result<()> {
    let (provider, listener) = fixture().await;
    let s = provider.create();
    let mut live = s.lane.log.subscribe(None)?;
    s.send(vec![Message::new("first")]).await?;
    let mut peer = accept(&listener).await;
    let r = request(&mut peer).await;
    complete(&mut peer, &r, "r1", "done").await;
    answer(&mut live).await?;
    s.send(vec![Message::new("unknown")]).await?;
    let _ = request(&mut peer).await;
    drop(peer);
    assert!(matches!(next(&mut live).await?, Event::Started));
    assert!(matches!(next(&mut live).await?, Event::Accepted(_)));
    assert_eq!(
        next(&mut live).await?,
        Event::Failed(dialog_segment::ProviderError::DeliveryUnknown)
    );
    assert!(
        timeout(Duration::from_millis(80), listener.accept())
            .await
            .is_err()
    );
    s.send(vec![Message::new("next")]).await?;
    let mut peer = accept(&listener).await;
    let r = request(&mut peer).await;
    assert!(r.get("previous_response_id").is_none());
    assert_eq!(r["input"].as_array().unwrap().len(), 4);
    assert_eq!(r["input"][0]["content"], "first");
    assert_eq!(r["input"][2]["content"][0]["text"], "done");
    assert_eq!(r["input"][3]["content"], "next");
    complete(&mut peer, &r, "r2", "ok").await;
    answer(&mut live).await?;
    Ok(())
}

#[tokio::test]
async fn a_rejected_parent_is_retried_only_once_and_only_before_output() -> Result<()> {
    for after_delta in [false, true] {
        let (provider, listener) = fixture().await;
        let s = provider.create();
        let mut live = s.lane.log.subscribe(None)?;
        s.send(vec![Message::new("first")]).await?;
        let mut peer = accept(&listener).await;
        let req = request(&mut peer).await;
        complete(&mut peer, &req, "r1", "ok").await;
        answer(&mut live).await?;
        s.send(vec![Message::new("next")]).await?;
        let r = request(&mut peer).await;
        let miss = json!({"type":"error","error":{"code":"previous_response_not_found","message":"private detail"}});
        if after_delta {
            emit(
                &mut peer,
                &r,
                json!({"type":"response.output_text.delta","delta":"partial"}),
            )
            .await;
        } else {
            emit(&mut peer, &r, miss.clone()).await;
            let fallback = request(&mut peer).await;
            assert!(fallback.get("previous_response_id").is_none());
        }
        emit(&mut peer, &r, miss).await;
        let error = timeout(Duration::from_secs(2), answer(&mut live))
            .await?
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Responses error: previous_response_not_found"
        );
        assert!(
            timeout(Duration::from_millis(60), peer.next())
                .await
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn unnamed_chatgpt_continuation_and_unscoped_error() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let provider = Transport::start(
        transport::Endpoint::Single(listener.local_addr()?.port()),
        "fake".into(),
    );
    let s = provider.create();
    let mut live = s.lane.log.subscribe(None)?;
    s.send(vec![Message::new("remember")]).await?;
    let mut peer = accept(&listener).await;
    for (i, text) in ["remember", "recall", "reject"].iter().enumerate() {
        if i > 0 {
            provider
                .resume(&s.id())?
                .send(vec![Message::new(*text)])
                .await?;
        }
        let frame = timeout(Duration::from_secs(3), peer.next())
            .await?
            .unwrap()?;
        let req: Value = serde_json::from_str(frame.to_text()?)?;
        assert!(req.get("stream_id").is_none());
        assert_eq!(req["input"], json!([{"role":"user","content":text}]));
        if i > 0 {
            assert_eq!(req["previous_response_id"], format!("resp_{i}"));
        }
        if i == 2 {
            peer.send(Frame::text(json!({"type":"error","status":429,"error":{"code":"rate_limit_exceeded","retry_after":7,"message":"private"}}).to_string())).await?;
            let e = answer(&mut live).await.unwrap_err();
            assert_eq!(
                e.downcast::<dialog_segment::ProviderError>().unwrap(),
                dialog_segment::ProviderError::RateLimited {
                    retry_after: Some(7)
                }
            );
        } else {
            for event in [
                json!({"type":"response.output_text.delta","delta":"ok"}),
                json!({"type":"response.completed","response":{"id":format!("resp_{}",i+1),"output":[{"type":"message","content":[{"text":"ok"}]}]}}),
            ] {
                peer.send(Frame::text(event.to_string())).await?;
            }
            assert_eq!(answer(&mut live).await?, "ok");
        }
    }
    Ok(())
}

use super::*;
use tempfile::tempdir;
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use tokio_tungstenite::accept_async;

struct Packet {
    conn: usize,
    body: Value,
    reply: oneshot::Sender<Vec<Value>>,
}
impl Packet {
    fn finish(self, id: &str) {
        self.reply
            .send(vec![
                json!({"type":"response.completed","response":{"id":id,"output":[
                    {"type":"reasoning","encrypted_content":"opaque"},
                    {"role":"assistant","content":"ok"}
                ]}}),
            ])
            .unwrap();
    }
    fn missing(self, progress: bool) {
        let mut events = vec![];
        if progress {
            events.push(json!({"type":"response.created"}));
        }
        events.push(json!({"type":"error","error":{"code":"previous_response_not_found"}}));
        self.reply.send(events).unwrap();
    }
}
struct Server {
    port: u16,
    rx: mpsc::UnboundedReceiver<Packet>,
    task: JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Server {
    async fn start() -> Self {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            for conn in 1.. {
                let (tcp, _) = l.accept().await.unwrap();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let mut ws = accept_async(tcp).await.unwrap();
                    while let Some(Ok(msg)) = ws.next().await {
                        let body: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
                        let (reply, done) = oneshot::channel();
                        if tx.send(Packet { conn, body, reply }).is_err() {
                            break;
                        }
                        let Ok(events) = done.await else { break };
                        for event in events {
                            if ws.send(Message::text(event.to_string())).await.is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        });
        Self { port, rx, task }
    }
    async fn recv(&mut self) -> Packet {
        let p = timeout(Duration::from_secs(2), self.rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(p.body.get("stream_id").is_none());
        assert_eq!(p.body["store"], false);
        p
    }
    async fn turn(&mut self, p: &Pool, key: &Key, id: &str) -> Value {
        let (out, body) = tokio::join!(p.send(key, id, id), async {
            let req = self.recv().await;
            let b = req.body.clone();
            req.finish(id);
            b
        });
        out.unwrap();
        body
    }
}
fn key(segment: &str) -> Key {
    Key {
        profile: "one".into(),
        segment: segment.into(),
    }
}
fn pool(path: &Path, s: &Server, limit: usize) -> Pool {
    Pool::open(
        path,
        HashMap::from([("one".into(), s.port)]),
        limit,
        Duration::from_secs(60),
    )
    .unwrap()
}

#[tokio::test]
async fn concurrent_segments_hold_separate_sockets_and_return_to_a() {
    let mut s = Server::start().await;
    let p = pool(Path::new(":memory:"), &s, 2);
    let (a, b) = (key("a"), key("b"));
    let (x, y, ()) = tokio::join!(p.send(&a, "1", "A"), p.send(&b, "1", "B"), async {
        let first = s.recv().await;
        let second = s.recv().await;
        assert_ne!(first.conn, second.conn);
        assert!(
            p.send(&a, "2", "A")
                .await
                .unwrap_err()
                .to_string()
                .contains("segment busy")
        );
        assert!(
            p.send(&key("c"), "1", "C")
                .await
                .unwrap_err()
                .to_string()
                .contains("pool busy")
        );
        for packet in [second, first] {
            let name = packet.body["input"][0]["content"]
                .as_str()
                .unwrap()
                .to_string();
            packet.finish(&name)
        }
    });
    x.unwrap();
    y.unwrap();
    let a1 = p.connection_id(&a);
    let next = s.turn(&p, &a, "2").await;
    assert_eq!(next["previous_response_id"], "A");
    assert_eq!(next["input"].as_array().unwrap().len(), 1);
    assert_eq!(a1, p.connection_id(&a));
    s.turn(&p, &key("c"), "c1").await;
    assert!(p.connection_id(&b).is_none());
    assert_eq!(a1, p.connection_id(&a));
    let cold = s.turn(&p, &b, "b2").await;
    assert!(cold.get("previous_response_id").is_none());
    assert_eq!(cold["input"][0]["content"], "B");
    assert_eq!(cold["input"][1]["encrypted_content"], "opaque");
}

#[tokio::test]
async fn ttl_and_restart_restore_durable_history_without_parent() {
    let mut s = Server::start().await;
    let dir = tempdir().unwrap();
    let path = dir.path().join("test.db");
    let a = key("a");
    let mut p = pool(&path, &s, 2);
    p.ttl = Duration::ZERO;
    s.turn(&p, &a, "one").await;
    let conn = p.connection_id(&a);
    p.reap();
    assert!(p.connection_id(&a).is_none());
    let next = s.turn(&p, &a, "two").await;
    assert!(next.get("previous_response_id").is_none());
    assert_ne!(p.connection_id(&a), conn);
    drop(p);
    let p = pool(&path, &s, 2);
    p.send(&a, "two", "two").await.unwrap();
    let third = s.turn(&p, &a, "three").await;
    assert_eq!(third["input"].as_array().unwrap().len(), 7);
    assert!(third.get("previous_response_id").is_none());
}

#[tokio::test]
async fn separate_profiles_can_share_the_same_local_segment_and_message_ids() {
    let mut s = Server::start().await;
    let mut t = Server::start().await;
    let mut p = pool(Path::new(":memory:"), &s, 2);
    p.ports.insert("two".into(), t.port);
    let a = key("a");
    let b = Key {
        profile: "two".into(),
        ..a.clone()
    };
    s.turn(&p, &a, "1").await;
    let frame = t.turn(&p, &b, "1").await;
    assert_eq!(frame["input"].as_array().unwrap().len(), 1);
    assert!(frame.get("previous_response_id").is_none());
    assert_ne!(p.connection_id(&a), p.connection_id(&b));
}

#[tokio::test]
async fn missing_parent_rebuilds_once_only_before_progress() {
    let mut s = Server::start().await;
    let p = pool(Path::new(":memory:"), &s, 1);
    let a = key("a");
    s.turn(&p, &a, "1").await;
    let (result, ()) = tokio::join!(p.send(&a, "2", "2"), async {
        s.recv().await.missing(false);
        let rebuilt = s.recv().await;
        assert!(rebuilt.body.get("previous_response_id").is_none());
        assert_eq!(rebuilt.body["input"].as_array().unwrap().len(), 4);
        rebuilt.finish("2");
    });
    result.unwrap();
    let (result, ()) = tokio::join!(p.send(&a, "3", "3"), async {
        s.recv().await.missing(true);
    });
    assert!(result.is_err());
    assert!(p.send(&a, "3", "3").await.is_err());
    assert!(s.rx.is_empty());
}

#[tokio::test]
async fn preflight_failure_is_retryable_but_delivery_unknown_survives_restart() {
    let mut s = Server::start().await;
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("lost.db");
    let mut p = pool(&path, &s, 1);
    let a = key("a");
    p.ports.insert("one".into(), 0);
    assert!(p.send(&a, "1", "first").await.is_err());
    p.ports.insert("one".into(), s.port);
    let (r, ()) = tokio::join!(p.send(&a, "1", "first"), async {
        drop(s.recv().await);
    });
    assert!(r.unwrap_err().to_string().contains("delivery unknown"));
    drop(p);
    let p = pool(&path, &s, 1);
    for id in ["1", "2"] {
        assert!(
            p.send(&a, id, "first")
                .await
                .unwrap_err()
                .to_string()
                .contains("delivery unknown")
        );
    }
    assert!(s.rx.is_empty());
}

#[tokio::test]
async fn cancelled_future_releases_slot_but_quarantines_ambiguous_segment() {
    let mut s = Server::start().await;
    let p = pool(Path::new(":memory:"), &s, 1);
    let a = key("a");
    let packet = tokio::select! {
        _=p.send(&a,"id","cancel me")=>panic!("unexpected completion"),
        req=s.recv()=>req
    };
    drop(packet);
    assert!(
        p.send(&a, "new", "held")
            .await
            .unwrap_err()
            .to_string()
            .contains("delivery unknown")
    );
    let next = s.turn(&p, &key("b"), "b").await;
    assert!(next.get("previous_response_id").is_none());
}

#[tokio::test]
async fn stale_cursor_forces_rebuild_on_a_new_connection() {
    let mut s = Server::start().await;
    let p = pool(Path::new(":memory:"), &s, 1);
    let a = key("a");
    s.turn(&p, &a, "first").await;
    let id = p.connection_id(&a);
    p.slots.lock().unwrap().idle.get_mut(&a).unwrap().cursor = 0;
    let frame = s.turn(&p, &a, "second").await;
    assert_ne!(p.connection_id(&a), id);
    assert!(frame.get("previous_response_id").is_none());
    assert_eq!(frame["input"].as_array().unwrap().len(), 4);
}

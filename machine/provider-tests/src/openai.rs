//! Scripted Responses over real loopback WebSocket connections.
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::{
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
    },
};

type Requests = Arc<Mutex<Vec<Value>>>;

pub struct Server {
    pub port: u16,
    task: JoinHandle<()>,
    requests: Requests,
}

impl Server {
    pub async fn start() -> Self {
        Self::with_model("fake").await
    }

    pub async fn with_model(model: &'static str) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Requests::default();
        let log = requests.clone();
        let task = tokio::spawn(async move {
            let mut peers = JoinSet::new();
            loop {
                tokio::select! {
                    Ok((tcp,_))=listener.accept()=>{
                        peers.spawn(serve(tcp,log.clone(),model));
                    }
                    Some(result)=peers.join_next()=>{result.unwrap();}
                }
            }
        });
        Self {
            port,
            task,
            requests,
        }
    }

    pub fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn frame(body: Value) -> Message {
    Message::text(body.to_string())
}

async fn serve(tcp: TcpStream, log: Requests, model: &str) {
    let mut ws = accept_hdr_async(tcp, |req: &Request, res: Response| {
        assert_eq!(req.uri().path(), "/v1/responses");
        assert_eq!(req.headers()["authorization"], "Bearer fixture");
        Ok(res)
    })
    .await
    .unwrap();
    let mut parent = None;
    let mut last_input = String::new();
    while let Some(Ok(Message::Text(text))) = ws.next().await {
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["type"], "response.create");
        assert_eq!(body["store"], false);
        assert_eq!(body["model"], model);
        for key in ["stream", "stream_id"] {
            assert!(body.get(key).is_none());
        }
        let n = {
            let mut sent = log.lock().unwrap();
            sent.push(body.clone());
            sent.len()
        };
        let input = body["input"].as_array().unwrap();
        let last = input.last().unwrap();
        if let Some(tools) = body.get("tools") {
            assert_eq!(tools.as_array().unwrap().len(), 1);
            assert_eq!(tools[0]["name"], "exec");
            assert_eq!(body["parallel_tool_calls"], false);
            if last["type"] == "function_call_output" {
                assert_eq!(body["previous_response_id"], "resp_tool");
                assert_eq!(input.len(), 1);
                assert_eq!(last["call_id"], "provider-1");
                if last_input == "exec-drop" {
                    return;
                }
                let result: Value = serde_json::from_str(last["output"].as_str().unwrap()).unwrap();
                let reply = result["status"].as_str().unwrap();
                let done = frame(
                    json!({"type":"response.completed","response":{"id":"resp_done","output":[
                        {"type":"message","role":"assistant","content":[{"type":"output_text","text":reply}]}
                    ]}}),
                );
                ws.send(done).await.unwrap();
                parent = Some("resp_done".to_string());
            } else {
                last_input = last["content"].as_str().unwrap().to_string();
                let args = json!({"argv":["/usr/bin/touch","marker"]});
                let call = json!({"type":"function_call","name":"exec","call_id":"provider-1","arguments":args.to_string()});
                ws.send(frame(json!({"type":"response.completed","response":{"id":"resp_tool","output":[call]}}))).await.unwrap();
                parent = Some("resp_tool".to_string());
            }
            continue;
        }
        let prompt = last["content"].as_str().unwrap();
        assert!(!prompt.starts_with("exec-"));
        let previous = body["previous_response_id"].as_str();
        if previous.is_some() {
            assert_eq!(previous, parent.as_deref());
        }
        let error = match prompt {
            "limited" => Some(
                json!({"type":"error","status":429,"error":{"message":"private failure detail"}}),
            ),
            "quota" => Some(
                json!({"type":"error","status":429,"error":{"code":"subscription_sharing_usage_limit_exceeded","resets_at":1820000000,"message":"private failure detail"}}),
            ),
            "throttle" => {
                Some(json!({"type":"error","error":{"code":"rate_limit_exceeded","retry_after":7}}))
            }
            "overflow" => Some(
                json!({"type":"response.failed","response":{"error":{"code":"context_length_exceeded","message":"private failure detail"}}}),
            ),
            "missing-parent" if previous.is_some() => Some(missing_parent()),
            "reject-twice" => Some(missing_parent()),
            _ => None,
        };
        if let Some(e) = error {
            if ws.send(frame(e)).await.is_err() {
                break;
            }
            continue;
        }
        let reply = if prompt == "second" {
            assert_eq!(last_input, "first");
            assert!(previous.is_some());
            assert_eq!(input.len(), 1);
            "again"
        } else {
            "привет"
        };
        let (first, rest) = reply.split_at(reply.char_indices().nth(2).unwrap().0);
        let delta = |s: &str| frame(json!({"type":"response.output_text.delta","delta":s}));
        if ws.send(delta(first)).await.is_err() {
            break;
        }
        match prompt {
            "stall" => {
                let _ = ws.next().await;
                return;
            }
            "truncated" => return,
            "malformed" => {
                let _ = ws.send(Message::text("{bad json}")).await;
                return;
            }
            "failed" => {
                let _ = ws.send(frame(json!({"type":"response.failed"}))).await;
                return;
            }
            "late-rejection" => {
                let _ = ws.send(frame(missing_parent())).await;
                continue;
            }
            _ => {}
        }
        let id = format!("resp_{n}");
        let done = frame(
            json!({"type":"response.completed","response":{"id":id,"output":[
                {"type":"reasoning","encrypted_content":"opaque","summary":[]},
                {"type":"message","role":"assistant","content":[{"type":"output_text","text":reply}]}
            ]}}),
        );
        if ws.send(delta(rest)).await.is_err() || ws.send(done).await.is_err() {
            break;
        }
        parent = Some(id);
        last_input = prompt.to_string();
    }
}

fn missing_parent() -> Value {
    json!({"type":"error","error":{"code":"previous_response_not_found"}})
}

//! A real loopback HTTP connection with a scripted Responses stream.
use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, task::JoinHandle};

type Requests = Arc<Mutex<Vec<Value>>>;

pub struct Server {
    pub port: u16,
    task: JoinHandle<()>,
    requests: Requests,
}

impl Server {
    pub async fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Requests::default();
        let app = Router::new()
            .route("/v1/models", get(models))
            .route("/v1/responses", post(respond))
            .with_state(requests.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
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

async fn models(headers: HeaderMap) -> Json<Value> {
    assert_eq!(headers["authorization"], "Bearer fixture");
    Json(json!({"models":[
        {"visibility":"hidden","slug":"wrong"},
        {"visibility":"list","slug":"fake"}
    ]}))
}

async fn respond(
    State(log): State<Requests>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    log.lock().unwrap().push(body.clone());
    if headers["authorization"] != "Bearer fixture"
        || body["stream"] != true
        || body["store"] != false
        || body["model"] != "fake"
        || body.get("tools").is_some()
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let input = body["input"].as_array().unwrap();
    let prompt = input.last().unwrap()["content"].as_str().unwrap();
    let text = match prompt {
        "quota" => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({"error":{
                    "code":"subscription_sharing_usage_limit_exceeded", "resets_at":1820000000,
                    "message":"private failure detail"
                }})),
            )
                .into_response();
        }
        "throttle" => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", "7")],
                Json(json!({"error":{"code":"rate_limit_exceeded","retry_after":40}})),
            )
                .into_response();
        }
        "http-error" => {
            return (StatusCode::TOO_MANY_REQUESTS, "private failure detail").into_response();
        }
        "second"
            if input.len() == 3
                && input[0]["content"] == "first"
                && input[1]["role"] == "assistant"
                && input[1]["content"][0]["text"] == "привет" =>
        {
            "again"
        }
        "second" => return StatusCode::CONFLICT.into_response(),
        _ => "привет",
    };
    let split = text.char_indices().nth(2).unwrap().0;
    let delta = |s: &str| {
        format!(
            "event: response.output_text.delta\r\ndata: {}\r\n\r\n",
            json!({"type":"response.output_text.delta","delta":s})
        )
    };
    let first = delta(&text[..split]);
    let body = match prompt {
        "stall" => Body::from_stream(
            stream::once(async move { Ok::<_, Infallible>(first) }).chain(stream::pending()),
        ),
        "overflow" => Body::from(format!(
            "data: {}\n\n",
            json!({"type":"response.failed","response":{
                "error":{"code":"context_length_exceeded","message":"private failure detail"}
            }})
        )),
        "truncated" => Body::from(first),
        "malformed" => Body::from(format!("{first}data: {{bad json}}\n\n")),
        "failed" => Body::from(format!("{first}data: {{\"type\":\"response.failed\"}}\n\n")),
        _ => {
            let done = json!({"type":"response.completed","response":{"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}]}});
            let wire = format!(": ping\n\n{first}{}data: {done}\n\n", delta(&text[split..]));
            // Split inside a multibyte character, not just between SSE events.
            let at = wire.find(text.chars().next().unwrap()).unwrap() + 1;
            let (a, b) = wire.as_bytes().split_at(at);
            Body::from_stream(stream::iter([
                Ok::<_, Infallible>(a.to_vec()),
                Ok(b.to_vec()),
            ]))
        }
    };
    ([("content-type", "text/event-stream")], body).into_response()
}

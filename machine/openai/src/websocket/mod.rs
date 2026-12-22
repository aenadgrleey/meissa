//! An unnamed Responses connection belongs to one segment at a time.
//! The parent response never leaves the socket which produced it.
mod pool;
pub use pool::Provider;

use crate::{TIMEOUT, classify_openai, consume};
use anyhow::{Context, Result, bail};
use dialog_segment::{EventLog, ProviderError};
use futures_util::{FutureExt, SinkExt, StreamExt};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{net::TcpStream, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{
        Error, Message, client::IntoClientRequest, handshake::client::Request, http::HeaderValue,
    },
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
const CONNECT: Duration = Duration::from_secs(30);

/// The authorization method fixes the destination. Never retry a credential
/// against another host, including after an authentication failure.
pub enum Access {
    Platform(String),
    Codex { token: String, account_id: String },
}

impl From<meissa_openai_auth::Credentials> for Access {
    fn from(value: meissa_openai_auth::Credentials) -> Self {
        Self::Codex {
            token: value.token,
            account_id: value.workspace_id,
        }
    }
}

impl Access {
    fn request(self) -> Result<(Request, bool)> {
        let (url, token, account) = match self {
            Self::Platform(token) => ("wss://api.openai.com/v1/responses", token, None),
            Self::Codex { token, account_id } => (
                "wss://chatgpt.com/backend-api/codex/responses",
                token,
                Some(account_id),
            ),
        };
        let mut request = url.into_client_request()?;
        let headers = request.headers_mut();
        let mut header = HeaderValue::from_str(&format!("Bearer {token}"))?;
        header.set_sensitive(true);
        headers.insert("Authorization", header);
        if let Some(id) = &account {
            anyhow::ensure!(!id.is_empty(), "Missing Codex workspace");
            let mut header = HeaderValue::from_str(id)?;
            header.set_sensitive(true);
            headers.insert("ChatGPT-Account-Id", header);
            headers.insert(
                "OpenAI-Beta",
                HeaderValue::from_static("responses_websockets=2026-02-06"),
            );
            headers.insert("originator", HeaderValue::from_static("meissa"));
            headers.insert(
                "User-Agent",
                HeaderValue::from_static(concat!("meissa/", env!("CARGO_PKG_VERSION"))),
            );
        }
        Ok((request, account.is_some()))
    }
}

#[derive(Clone)]
pub(super) enum Endpoint {
    ChatGpt(Option<String>),
    Managed {
        access: std::sync::Arc<dyn Fn() -> Result<Access> + Send + Sync>,
        allowed: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    },
    #[cfg(any(test, feature = "local-test-server"))]
    Loopback(u16),
}

impl Endpoint {
    async fn connect(self) -> Result<(Socket, bool)> {
        let (request, codex) = match self {
            Self::Managed { access, .. } => tokio::task::spawn_blocking(move || access())
                .await?
                .map_err(|_| ProviderError::AuthenticationRequired)?
                .request()?,
            Self::ChatGpt(account) => {
                let value = tokio::task::spawn_blocking(move || {
                    meissa_openai_auth::account(
                        account.as_deref(),
                        meissa_openai_auth::Action::Read,
                    )
                })
                .await?
                .ok()
                .flatten()
                .ok_or(ProviderError::AuthenticationRequired)?;
                Access::from(value).request()?
            }
            #[cfg(any(test, feature = "local-test-server"))]
            Self::Loopback(port) => {
                let mut request =
                    format!("ws://127.0.0.1:{port}/v1/responses").into_client_request()?;
                request
                    .headers_mut()
                    .insert("Authorization", HeaderValue::from_static("Bearer fixture"));
                (request, false)
            }
        };
        match connect_async(request).await {
            Ok((socket, _)) => Ok((socket, codex)),
            Err(Error::Http(response)) => {
                let delay = response
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|s| s.trim().parse().ok());
                let body = response
                    .body()
                    .as_deref()
                    .and_then(|b| serde_json::from_slice(b).ok())
                    .unwrap_or(Value::Null);
                bail!(classify_openai(
                    Some(response.status().as_u16()),
                    delay,
                    &body
                ))
            }
            Err(_) => bail!(ProviderError::Unavailable),
        }
    }
}

pub(super) struct Connection {
    socket: Socket,
    parent: String,
    codex: bool,
}

impl Connection {
    // Before any write, a closed idle socket can be replaced safely. Unexpected
    // data could be a late event from an earlier turn, so discard that socket too.
    async fn ready(&mut self) -> bool {
        loop {
            match self.socket.next().now_or_never() {
                None => return true,
                Some(Some(Ok(Message::Pong(_)))) => continue,
                Some(Some(Ok(Message::Ping(_)))) => {
                    if self.socket.flush().await.is_err() {
                        return false;
                    }
                }
                _ => return false,
            }
        }
    }
}

pub(super) async fn stream(
    endpoint: Endpoint,
    cached: Option<Connection>,
    model: &str,
    history: &[Value],
    start: usize,
    log: &EventLog,
    tools: bool,
) -> Result<(String, Vec<Value>, Connection)> {
    let (mut socket, mut parent, codex) = timeout(CONNECT, async {
        if let Some(mut c) = cached
            && c.ready().await
        {
            return Ok((c.socket, Some(c.parent), c.codex));
        }
        endpoint
            .clone()
            .connect()
            .await
            .map(|(socket, codex)| (socket, None, codex))
    })
    .await
    .map_err(|_| ProviderError::Unavailable)?
    .map_err(|err| {
        err.downcast::<ProviderError>()
            .unwrap_or(ProviderError::Unavailable)
    })?;

    // Once a write starts, any interruption has unknown delivery. Only an
    // explicit parent rejection before progress permits one full-history retry.
    timeout(TIMEOUT, async {
        'submit: loop {
            let mut body = json!({"type":"response.create","model":model,"store":false,
                "include":["reasoning.encrypted_content"]});
            if codex {
                body["stream"] = json!(true);
                body["tool_choice"] = json!("auto");
                body["parallel_tool_calls"] = json!(false);
                body["tools"] = json!([]);
            }
            if tools {
                body["tools"] = json!([crate::agent::definition()]);
                body["parallel_tool_calls"] = json!(false);
            }
            if let Some(id) = &parent {
                body["previous_response_id"] = json!(id);
                body["input"] = json!(&history[start..]);
            } else {
                body["input"] = json!(history);
            }
            if let Endpoint::Managed { allowed, .. } = &endpoint
                && !allowed()
            {
                bail!(ProviderError::Other("Sending stopped".into()))
            }
            socket.send(Message::text(body.to_string())).await?;
            let mut started = false;
            loop {
                let frame = socket.next().await.context("Socket closed")??;
                let text = match frame {
                    Message::Text(text) => text,
                    Message::Ping(_) => {
                        socket.flush().await?;
                        continue;
                    }
                    Message::Pong(_) => continue,
                    _ => bail!(ProviderError::DeliveryUnknown),
                };
                let event: Value = serde_json::from_str(&text)?;
                let kind = event["type"].as_str().context("Missing event type")?;
                if kind == "error"
                    && !started
                    && parent.is_some()
                    && event["error"]["code"] == "previous_response_not_found"
                {
                    parent = None;
                    continue 'submit;
                }
                started = true;
                let response_id = event["response"]["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if let Some((answer, output)) = consume(event, log)? {
                    let parent = response_id.context("Missing completed response ID")?;
                    return Ok((
                        answer,
                        output,
                        Connection {
                            socket,
                            parent,
                            codex,
                        },
                    ));
                }
            }
        }
    })
    .await
    .map_err(|_| ProviderError::DeliveryUnknown)?
}

#[test]
fn credentials_are_scoped_to_one_websocket_backend() -> Result<()> {
    let (public, is_codex) = Access::Platform("fixture".into()).request()?;
    assert!(!is_codex);
    assert_eq!(public.uri(), "wss://api.openai.com/v1/responses");
    assert!(!public.headers().contains_key("ChatGPT-Account-Id"));
    let (codex, is_codex) = Access::Codex {
        token: "fixture".into(),
        account_id: "workspace".into(),
    }
    .request()?;
    assert!(is_codex);
    assert_eq!(codex.uri(), "wss://chatgpt.com/backend-api/codex/responses");
    assert_eq!(codex.headers()["ChatGPT-Account-Id"], "workspace");
    assert!(codex.headers()["Authorization"].is_sensitive());
    assert!(codex.headers().contains_key("OpenAI-Beta"));
    assert!(
        Access::Codex {
            token: "fixture".into(),
            account_id: String::new()
        }
        .request()
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn codex_socket_continues_a_turn_and_accepts_tool_results() -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await?;
        let mut ws = tokio_tungstenite::accept_async(tcp).await?;
        for (parent, next, tools) in [("first", "second", false), ("second", "third", true)] {
            let frame = ws.next().await.context("Missing request")??;
            let body: Value = serde_json::from_str(frame.to_text()?)?;
            assert_eq!(body["type"], "response.create");
            assert_eq!(body["previous_response_id"], parent);
            assert_eq!(body["store"], false);
            assert_eq!(body["stream"], true);
            assert_eq!(body["parallel_tool_calls"], false);
            assert_eq!(body["tools"].as_array().unwrap().len(), usize::from(tools));
            assert_eq!(body["input"].as_array().unwrap().len(), 1);
            if tools {
                assert_eq!(body["input"][0]["type"], "function_call_output");
            }
            for event in [
                json!({"type":"codex.rate_limits","rate_limits":{}}),
                json!({"type":"response.output_text.delta","delta":"ok"}),
                json!({"type":"response.completed","response":{"id":next,"output":[{"type":"message","content":[{"text":"ok"}]}]}}),
            ] {
                ws.send(Message::text(event.to_string())).await?;
            }
        }
        Ok::<_, anyhow::Error>(())
    });
    let (socket, _) = connect_async(format!("ws://127.0.0.1:{port}")).await?;
    let mut connection = Connection {
        socket,
        parent: "first".into(),
        codex: true,
    };
    let log = EventLog::new("segment".into());
    let mut history = vec![json!({"role":"user","content":"first"})];
    for (item, tools) in [
        (json!({"role":"user","content":"continue"}), false),
        (
            json!({"type":"function_call_output","call_id":"call","output":"denied"}),
            true,
        ),
    ] {
        let start = history.len();
        history.push(item);
        let (answer, output, next) = stream(
            Endpoint::Loopback(port),
            Some(connection),
            "fixture",
            &history,
            start,
            &log,
            tools,
        )
        .await?;
        assert_eq!(answer, "ok");
        history.extend(output);
        connection = next;
    }
    server.await??;
    assert_eq!(connection.parent, "third");
    Ok(())
}

#[tokio::test]
async fn a_stopped_profile_cannot_write_to_an_open_socket() -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("ws://{}", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await?;
        let mut ws = tokio_tungstenite::accept_async(tcp).await?;
        // Dropping a socket without a close frame can also yield a reset.
        assert!(!matches!(
            ws.next().await,
            Some(Ok(Message::Text(_) | Message::Binary(_)))
        ));
        Ok::<_, anyhow::Error>(())
    });
    let (socket, _) = connect_async(url).await?;
    let endpoint = Endpoint::Managed {
        access: std::sync::Arc::new(|| panic!("expected an existing socket")),
        allowed: std::sync::Arc::new(|| false),
    };
    let cached = Connection {
        socket,
        parent: "existing".into(),
        codex: true,
    };
    let log = EventLog::new("stopped".into());
    let result = timeout(
        Duration::from_secs(5),
        stream(
            endpoint,
            Some(cached),
            "fixture",
            &[json!({"role":"user","content":"held"})],
            0,
            &log,
            false,
        ),
    )
    .await?;
    let error = result.err().context("Unexpected successful send")?;
    assert_eq!(
        error.downcast_ref::<ProviderError>(),
        Some(&ProviderError::Other("Sending stopped".into()))
    );
    server.await??;
    Ok(())
}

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
    tungstenite::{Error, Message, client::IntoClientRequest, http::HeaderValue},
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
const CONNECT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub(super) enum Endpoint {
    ChatGpt(Option<String>),
    #[cfg(any(test, feature = "local-test-server"))]
    Loopback(u16),
}

impl Endpoint {
    async fn connect(self) -> Result<Socket> {
        let (url, credential) = match self {
            Self::ChatGpt(account) => (
                "wss://api.openai.com/v1/responses".to_owned(),
                tokio::task::spawn_blocking(move || {
                    meissa_openai_auth::account_access(account.as_deref())
                })
                .await?
                .map_err(|_| ProviderError::AuthenticationRequired)?,
            ),
            #[cfg(any(test, feature = "local-test-server"))]
            Self::Loopback(port) => (
                format!("ws://127.0.0.1:{port}/v1/responses"),
                "fixture".to_owned(),
            ),
        };
        let mut request = url.into_client_request()?;
        let mut header = HeaderValue::from_str(&format!("Bearer {credential}"))?;
        header.set_sensitive(true);
        request.headers_mut().insert("Authorization", header);
        match connect_async(request).await {
            Ok((socket, _)) => Ok(socket),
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
    let (mut socket, mut parent) = timeout(CONNECT, async {
        if let Some(mut c) = cached
            && c.ready().await
        {
            return Ok((c.socket, Some(c.parent)));
        }
        endpoint.connect().await.map(|socket| (socket, None))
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
                    return Ok((answer, output, Connection { socket, parent }));
                }
            }
        }
    })
    .await
    .map_err(|_| ProviderError::DeliveryUnknown)?
}

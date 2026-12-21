use super::{Command, Lane, Link};
use anyhow::{Context, Result, anyhow, bail};
use dialog_segment::{Event, ProviderError};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    net::TcpStream,
    sync::mpsc,
    time::{Instant, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error, Message, client::IntoClientRequest, http::HeaderValue},
};
use uuid::Uuid;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
const CONNECT: Duration = Duration::from_secs(30);
const TURN: Duration = Duration::from_secs(120);

#[derive(Clone)]
pub(super) enum Endpoint {
    ChatGpt {
        named: bool,
    },
    #[cfg(test)]
    Local(u16),
    Profile(String),
    #[cfg(any(test, feature = "loopback"))]
    Single(u16),
}

impl Endpoint {
    fn named(&self) -> bool {
        match self {
            Self::ChatGpt { named } => *named,
            #[cfg(test)]
            Self::Local(_) => true,
            Self::Profile(_) => false,
            #[cfg(any(test, feature = "loopback"))]
            Self::Single(_) => false,
        }
    }
    async fn connect(&self) -> Result<Socket> {
        self.connect_with_beta(false).await
    }

    async fn connect_with_beta(&self, beta: bool) -> Result<Socket> {
        let (url, token) = match self {
            Self::ChatGpt { .. } | Self::Profile(_) => {
                let profile = match self {
                    Self::Profile(label) => Some(label.clone()),
                    _ => None,
                };
                let token = tokio::task::spawn_blocking(move || {
                    let http = reqwest::blocking::Client::builder()
                        .timeout(CONNECT)
                        .redirect(reqwest::redirect::Policy::none())
                        .build()?;
                    if let Some(label) = profile {
                        return meissa_openai_auth::profile_access(&http, &label);
                    }
                    #[cfg(test)]
                    if let Some(label) = std::env::var_os("MEISSA_WS_PROFILE") {
                        let label = label
                            .into_string()
                            .map_err(|_| anyhow!("Invalid account label"))?;
                        return meissa_openai_auth::profile_access(&http, &label);
                    }
                    meissa_openai_auth::access(&http)
                })
                .await?
                .map_err(|_| ProviderError::AuthenticationRequired)?;
                ("wss://api.openai.com/v1/responses".to_string(), token)
            }
            #[cfg(test)]
            Self::Local(port) => (
                format!("ws://127.0.0.1:{port}/v1/responses"),
                "fixture".into(),
            ),
            #[cfg(any(test, feature = "loopback"))]
            Self::Single(port) => (
                format!("ws://127.0.0.1:{port}/v1/responses"),
                "fixture".into(),
            ),
        };
        let mut request = url.into_client_request()?;
        let mut header = HeaderValue::from_str(&format!("Bearer {token}"))?;
        header.set_sensitive(true);
        request.headers_mut().insert("Authorization", header);
        if beta {
            request.headers_mut().insert(
                "OpenAI-Beta",
                HeaderValue::from_static("responses_websockets=2026-02-06"),
            );
        }
        // Suppress raw handshake bodies and response headers in diagnostics.
        match connect_async(request).await {
            Ok((socket, _)) => Ok(socket),
            Err(Error::Http(response)) => {
                let retry_after = response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse().ok());
                let body = response
                    .body()
                    .as_deref()
                    .and_then(|b| serde_json::from_slice(b).ok())
                    .unwrap_or(Value::Null);
                bail!(segment_openai::classify_openai(
                    Some(response.status().as_u16()),
                    retry_after,
                    &body
                ))
            }
            Err(Error::Tls(_)) => bail!("WebSocket TLS failed"),
            Err(_) => bail!("WebSocket connection failed"),
        }
    }
}

struct Turn {
    lane: Arc<Lane>,
    request: Uuid,
    input: Vec<Value>,
    previous: Option<String>,
    started: bool,
    deadline: Instant,
}

impl Turn {
    fn frame(&self, model: &str, stream: Uuid) -> Message {
        let mut body = json!({
            "type":"response.create", "model":model,
            "store":false, "include":["reasoning.encrypted_content"],
        });
        if !stream.is_nil() {
            body["stream_id"] = json!(stream.to_string());
        }
        let mut input = if let Some(id) = &self.previous {
            body["previous_response_id"] = json!(id);
            Vec::new()
        } else {
            self.lane.state.lock().unwrap().history.clone()
        };
        input.extend(self.input.iter().cloned());
        body["input"] = Value::Array(input);
        Message::text(body.to_string())
    }

    fn stop(self, event: Event) {
        let mut state = self.lane.state.lock().unwrap();
        state.active = None;
        // Retire the stream. Late events cannot complete a later request.
        state.link = None;
        self.lane.log.push(event);
    }

    fn complete(self, connection: Uuid, stream: Uuid, response: &Value) {
        let Some(id) = response["id"].as_str().filter(|s| !s.is_empty()) else {
            return self.stop(Event::Failed(ProviderError::DeliveryUnknown));
        };
        let Some(output) = response["output"].as_array() else {
            return self.stop(Event::Failed(ProviderError::DeliveryUnknown));
        };
        let answer: String = output
            .iter()
            .filter(|v| v["type"] == "message")
            .filter_map(|v| v["content"].as_array())
            .flatten()
            .filter_map(|p| p["text"].as_str().or_else(|| p["refusal"].as_str()))
            .collect();
        if answer.is_empty() {
            return self.stop(Event::Failed(ProviderError::DeliveryUnknown));
        }
        let mut state = self.lane.state.lock().unwrap();
        state.history.extend(self.input);
        state.history.extend(output.iter().cloned());
        state.link = Some(Link {
            connection,
            stream,
            response: id.into(),
            #[cfg(test)]
            incremental: self.previous.is_some(),
        });
        state.active = None;
        self.lane.log.push(Event::Answer(answer));
        self.lane.log.push(Event::Finished);
    }
}

struct Connection {
    socket: Socket,
    id: Uuid,
    streams: usize,
    active: HashMap<Uuid, Turn>,
}

impl Connection {
    async fn write(&mut self, stream: Uuid, model: &str) -> Result<()> {
        let frame = self.active[&stream].frame(model, stream);
        timeout(CONNECT, self.socket.send(frame))
            .await?
            .map_err(|_| anyhow!("Transport write failed"))
    }

    async fn receive(&mut self, frame: Option<Result<Message, Error>>, model: &str) -> Result<()> {
        let text = match frame {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Ping(_))) => {
                timeout(CONNECT, self.socket.flush()).await??;
                return Ok(());
            }
            Some(Ok(Message::Pong(_))) => return Ok(()),
            Some(Ok(Message::Close(frame))) => bail!(
                "Socket closed (code {:?})",
                frame.map(|f| u16::from(f.code))
            ),
            Some(Err(_)) => bail!("Socket read failed"),
            None => bail!("Socket EOF"),
            _ => bail!("Unexpected frame type"),
        };
        let value: Value =
            serde_json::from_str(&text).map_err(|_| anyhow!("Invalid event JSON"))?;
        let kind = value["type"].as_str().context("Missing event type")?;
        let stream = if let Some(id) = value["stream_id"].as_str() {
            Uuid::parse_str(id).context("Malformed stream ID")?
        } else if self.active.contains_key(&Uuid::nil()) {
            Uuid::nil()
        } else if kind == "error" {
            bail!(
                "Unscoped Responses error, HTTP {:?}",
                value["status"].as_u64()
            )
        } else if !kind.starts_with("response.") {
            return Ok(());
        } else {
            bail!("Missing stream ID on response event")
        };
        let Some(turn) = self.active.get_mut(&stream) else {
            return Ok(());
        };
        match kind {
            "response.output_text.delta" | "response.refusal.delta" => {
                turn.started = true;
                let text = value["delta"].as_str().context("Missing text delta")?;
                turn.lane.log.push(Event::TextDelta(text.to_owned()));
            }
            "response.completed" => {
                self.active
                    .remove(&stream)
                    .unwrap()
                    .complete(self.id, stream, &value["response"])
            }
            "error"
                if !turn.started
                    && turn.previous.is_some()
                    && value["error"]["code"] == "previous_response_not_found" =>
            {
                // The service explicitly rejected the parent before generation.
                // Rebuild once without a parent. Never retry an ambiguous write.
                turn.previous = None;
                self.write(stream, model).await?;
            }
            "error" | "response.failed" | "response.incomplete" => {
                let failure = segment_openai::classify_openai(None, None, &value);
                self.active
                    .remove(&stream)
                    .unwrap()
                    .stop(Event::Failed(failure));
            }
            _ => turn.started = true,
        }
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        for (_, turn) in self.active.drain() {
            turn.stop(Event::Failed(ProviderError::DeliveryUnknown));
        }
    }
}

async fn read(connection: &mut Option<Connection>) -> Option<Result<Message, Error>> {
    match connection {
        Some(c) => c.socket.next().await,
        None => std::future::pending().await,
    }
}

pub(super) async fn run(
    endpoint: Endpoint,
    model: String,
    mut rx: mpsc::UnboundedReceiver<Command>,
) {
    let mut connection: Option<Connection> = None;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            cmd=rx.recv()=>match cmd{
                None=>break,
                Some(Command::Cancel(request))=>{
                    if let Some(c)=&mut connection && let Some(id)=c.active.iter().find(|(_,t)|t.request==request).map(|(s,_)|*s){
                        c.active.remove(&id).unwrap().stop(Event::Cancelled);
                    }
                }
                Some(Command::Submit{lane, request, messages})=>{
                    submit(&mut connection, &endpoint, &model, lane, request, messages).await;
                }
            },
            frame=read(&mut connection)=>{
                let c=connection.as_mut().unwrap();
                if c.receive(frame,&model).await.is_err() {
                    for (_,turn) in c.active.drain() {
                        turn.stop(Event::Failed(ProviderError::DeliveryUnknown));
                    }
                    connection=None;
                }
            }
            _=tick.tick(), if connection.is_some()=>{
                let c=connection.as_mut().unwrap();
                let expired:Vec<_>=c.active.iter().filter_map(|(s,t)|(Instant::now()>=t.deadline).then_some(*s)).collect();
                for s in expired{
                    c.active.remove(&s).unwrap().stop(Event::Failed(ProviderError::DeliveryUnknown));
                }
            }
        }
    }
}

async fn submit(
    connection: &mut Option<Connection>,
    endpoint: &Endpoint,
    model: &str,
    lane: Arc<Lane>,
    request: Uuid,
    messages: Vec<dialog_segment::Message>,
) {
    let mut turn = Turn {
        lane,
        request,
        previous: None,
        started: false,
        deadline: Instant::now() + TURN,
        input: messages
            .into_iter()
            .map(|m| json!({"role":"user","content":m.text}))
            .collect(),
    };
    if let Some(c) = connection.as_ref()
        && (c.streams >= 32
            || (!endpoint.named()
                && c.streams > 0
                && turn
                    .lane
                    .state
                    .lock()
                    .unwrap()
                    .link
                    .as_ref()
                    .is_none_or(|l| l.connection != c.id)))
        && c.active.is_empty()
    {
        *connection = None;
    }
    if connection.is_none() {
        match timeout(CONNECT, endpoint.connect()).await {
            Ok(Ok(socket)) => {
                *connection = Some(Connection {
                    socket,
                    id: Uuid::new_v4(),
                    streams: 0,
                    active: HashMap::new(),
                })
            }
            Ok(Err(e)) => {
                turn.stop(Event::Failed(
                    e.downcast::<ProviderError>()
                        .unwrap_or(ProviderError::Unavailable),
                ));
                return;
            }
            Err(_) => {
                turn.stop(Event::Failed(ProviderError::Unavailable));
                return;
            }
        }
    }
    let c = connection.as_mut().unwrap();
    let link = turn
        .lane
        .state
        .lock()
        .unwrap()
        .link
        .take()
        .filter(|l| l.connection == c.id);
    let stream = match link {
        Some(link) => {
            turn.previous = Some(link.response);
            link.stream
        }
        None if !endpoint.named() && c.streams == 0 => {
            c.streams = 1;
            Uuid::nil()
        }
        None if !endpoint.named() => {
            turn.stop(Event::Failed(ProviderError::Other("WebSocket busy".into())));
            return;
        }
        None if c.streams < 32 => {
            c.streams += 1;
            Uuid::new_v4()
        }
        None => {
            turn.stop(Event::Failed(ProviderError::Other(
                "WebSocket stream limit reached".into(),
            )));
            return;
        }
    };
    c.active.insert(stream, turn);
    if c.write(stream, model).await.is_err() {
        *connection = None;
    }
}

#[cfg(test)]
mod probes;

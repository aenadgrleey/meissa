mod error;
use dialog_segment::ProviderError;
pub use error::classify_openai;
use meissa_openai_auth as auth;

use anyhow::{Context, Result, bail, ensure};
use dialog_segment::{
    DialogSegment, DialogSegmentId, Event, EventLog, Message, OpenSegment, OpenedSegment,
    async_trait,
};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

const TIMEOUT: Duration = Duration::from_secs(120);

async fn token() -> Result<String> {
    // The original Keychain helper uses blocking reqwest. Keep it off Tokio workers.
    tokio::task::spawn_blocking(|| {
        let client = reqwest::blocking::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        auth::access(&client).map_err(|_| ProviderError::AuthenticationRequired.into())
    })
    .await?
}

#[derive(Clone, Copy)]
enum Endpoint {
    ChatGpt,
    #[cfg(feature = "local-test-server")]
    Loopback(u16),
}

impl Endpoint {
    async fn request(
        self,
        http: &Client,
        method: reqwest::Method,
        path: &str,
    ) -> Result<reqwest::RequestBuilder> {
        match self {
            Self::ChatGpt => Ok(http
                .request(method, format!("https://api.openai.com/v1/{path}"))
                .bearer_auth(token().await?)),
            #[cfg(feature = "local-test-server")]
            Self::Loopback(port) => Ok(http
                .request(method, format!("http://127.0.0.1:{port}/v1/{path}"))
                .bearer_auth("fixture")),
        }
    }
}

pub struct Provider(Endpoint);

impl Provider {
    pub fn chatgpt() -> Self {
        Self(Endpoint::ChatGpt)
    }

    #[cfg(feature = "local-test-server")]
    pub fn loopback(port: u16) -> Self {
        Self(Endpoint::Loopback(port))
    }
}

#[async_trait]
impl dialog_segment::Provider for Provider {
    async fn open(&self, request: OpenSegment<'_>) -> Result<OpenedSegment, ProviderError> {
        if request.checkpoint.is_some_and(|c| c.pending) {
            return Err(ProviderError::DeliveryUnknown);
        }
        let mut prompt = request.context.initial_prompt();
        if !request.context.history.is_empty() {
            let history = serde_json::to_string(request.context.history)
                .map_err(|_| ProviderError::Other("Invalid local history".into()))?;
            prompt.push_str(&format!(
                "Prior [user messages, assistant answer] pairs (context only): {history}\n"
            ));
        }
        let builder = match self.0 {
            Endpoint::ChatGpt => Client::builder(),
            #[cfg(feature = "local-test-server")]
            Endpoint::Loopback(_) => Client::builder().no_proxy(),
        };
        open(self.0, builder, prompt).await.map_err(|e| {
            e.downcast::<ProviderError>()
                .unwrap_or(ProviderError::Unavailable)
        })
    }
}

pub async fn connect() -> Result<OpenedSegment> {
    open(Endpoint::ChatGpt, Client::builder(), String::new()).await
}

#[cfg(feature = "local-test-server")]
pub async fn connect_local(port: u16) -> Result<OpenedSegment> {
    open(
        Endpoint::Loopback(port),
        Client::builder().no_proxy(),
        String::new(),
    )
    .await
}

async fn open(
    endpoint: Endpoint,
    builder: reqwest::ClientBuilder,
    prompt: String,
) -> Result<OpenedSegment> {
    let http = builder
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let response = endpoint
        .request(&http, reqwest::Method::GET, "models")
        .await?
        .send()
        .await
        .map_err(|_| ProviderError::Unavailable)?;
    let catalog: Value = error::checked(response).await?.json().await?;
    let model = catalog["models"]
        .as_array()
        .context("Missing model catalog")?
        .iter()
        .find(|m| m["visibility"] == "list")
        .and_then(|m| m["slug"].as_str())
        .context("No visible model")?
        .to_owned();
    let log = EventLog::new(uuid::Uuid::new_v4().to_string());
    Ok(OpenedSegment {
        events: log.subscribe(None)?,
        segment: Box::new(OpenAi {
            endpoint,
            http,
            model,
            log,
            prompt,
            state: Default::default(),
        }),
    })
}

struct OpenAi {
    prompt: String,
    endpoint: Endpoint,
    http: Client,
    model: String,
    log: EventLog,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    history: Vec<Value>,
    cancel: Option<watch::Sender<bool>>,
}

#[async_trait]
impl DialogSegment for OpenAi {
    fn id(&self) -> DialogSegmentId {
        self.log.id()
    }

    async fn send(&self, mut messages: Vec<Message>) -> Result<()> {
        let (cancel, mut cancelled) = watch::channel(false);
        let mut history = {
            let mut state = self.state.lock().unwrap();
            ensure!(state.cancel.is_none(), "Segment busy");
            self.log.validate_batch(&messages)?;
            state.cancel = Some(cancel);
            self.log.push(Event::Started);
            for m in &messages {
                self.log.push(Event::Accepted(m.clone()));
            }
            state.history.clone()
        };
        if history.is_empty() && !self.prompt.is_empty() {
            messages[0].text = format!("{}\nCurrent message: {}", self.prompt, messages[0].text);
        }
        history.extend(
            messages
                .into_iter()
                .map(|m| json!({"role":"user","content":m.text})),
        );
        let endpoint = self.endpoint;
        let (http, model, log, state) = (
            self.http.clone(),
            self.model.clone(),
            self.log.clone(),
            self.state.clone(),
        );
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = cancelled.changed() => None,
                response = stream(endpoint,&http, &model, &history, &log) => Some(response),
            };
            let mut state = state.lock().unwrap();
            state.cancel = None;
            if *cancelled.borrow() {
                log.push(Event::Cancelled);
                return;
            }
            match result {
                Some(Ok((answer, output))) => {
                    history.extend(output);
                    state.history = history;
                    log.push(Event::Answer(answer));
                    log.push(Event::Finished);
                }
                Some(Err(e)) => log.push(Event::Failed(
                    e.downcast::<ProviderError>()
                        .unwrap_or(ProviderError::DeliveryUnknown),
                )),
                None => log.push(Event::Cancelled),
            }
        });
        Ok(())
    }

    async fn cancel(&self) -> Result<()> {
        if let Some(cancel) = &self.state.lock().unwrap().cancel {
            cancel.send_replace(true);
        }
        Ok(())
    }
}

async fn stream(
    endpoint: Endpoint,
    http: &Client,
    model: &str,
    history: &[Value],
    log: &EventLog,
) -> Result<(String, Vec<Value>)> {
    let response = endpoint
        .request(http, reqwest::Method::POST, "responses")
        .await?
        .json(&json!({"model":model,"store":false,"stream":true,"input":history}))
        .send()
        .await
        .map_err(|err| {
            if err.is_connect() {
                ProviderError::Unavailable
            } else {
                ProviderError::DeliveryUnknown
            }
        })?;
    let mut res = error::checked(response).await?;
    // Responses sends one JSON object per data line. Decode only complete lines
    // because HTTP may split even a single UTF-8 character across chunks.
    let mut line = Vec::new();
    while let Some(chunk) = res.chunk().await? {
        for bytes in chunk.split_inclusive(|b| *b == b'\n') {
            line.extend_from_slice(bytes);
            if !line.ends_with(b"\n") {
                continue;
            }
            if let Some(data) = line.strip_prefix(b"data:")
                && let Some(answer) = consume(serde_json::from_slice(data)?, log)?
            {
                return Ok(answer);
            }
            line.clear();
        }
    }
    bail!(ProviderError::DeliveryUnknown)
}

fn consume(event: Value, log: &EventLog) -> Result<Option<(String, Vec<Value>)>> {
    match event["type"].as_str() {
        Some("response.output_text.delta" | "response.refusal.delta") => {
            log.push(Event::TextDelta(
                event["delta"].as_str().context("Missing delta")?.to_owned(),
            ));
        }
        Some("response.completed") => {
            let output = event["response"]["output"]
                .as_array()
                .context("Missing output")?;
            let answer: String = output
                .iter()
                .filter(|v| v["type"] == "message")
                .filter_map(|m| m["content"].as_array())
                .flatten()
                .filter_map(|p| p["text"].as_str().or_else(|| p["refusal"].as_str()))
                .collect();
            ensure!(!answer.is_empty(), "No answer in completed response");
            return Ok(Some((answer, output.clone())));
        }
        Some("response.failed" | "response.incomplete" | "error") => {
            bail!(classify_openai(None, None, &event))
        }
        _ => {}
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancel_before_dispatch() {
        let segment = OpenAi {
            prompt: String::new(),
            endpoint: Endpoint::ChatGpt,
            http: Client::new(),
            model: "test".into(),
            log: EventLog::new("test".into()),
            state: Default::default(),
        };
        let mut events = segment.log.subscribe(None).unwrap();
        let batch = vec![Message::new("test")];
        segment.send(batch.clone()).await.unwrap();
        assert!(segment.send(batch).await.is_err());
        segment.cancel().await.unwrap();
        assert_eq!(events.recv().await.unwrap().event, Event::Started);
        assert!(matches!(
            events.recv().await.unwrap().event,
            Event::Accepted(_)
        ));
        assert_eq!(events.recv().await.unwrap().event, Event::Cancelled);
        assert!(segment.state.lock().unwrap().history.is_empty());
    }

    #[tokio::test]
    async fn streamed_text_matches_the_message_saved_for_followup() -> Result<()> {
        let log = EventLog::new("test".into());
        let mut events = log.subscribe(None)?;
        for part in ["При", "вет"] {
            let delta = json!({"type":"response.output_text.delta", "delta":part});
            assert!(consume(delta, &log)?.is_none());
            assert_eq!(
                events.recv().await.unwrap().event,
                Event::TextDelta(part.into())
            );
        }
        let output = json!([{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Привет"}]}]);
        let completed = json!({"type":"response.completed", "response":{"output":output}});
        let (answer, history) = consume(completed, &log)?.unwrap();
        assert_eq!(answer, "Привет");
        assert_eq!(history, output.as_array().unwrap().as_slice());
        Ok(())
    }

    #[test]
    fn errors_are_not_answers() {
        let log = EventLog::new("test".into());
        for event in [
            "response.failed",
            "response.incomplete",
            "error",
            "response.completed",
        ] {
            assert!(consume(json!({"type":event}), &log).is_err());
        }
    }
}

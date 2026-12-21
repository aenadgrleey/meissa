use meissa_openai_auth as auth;

use agent_session::{
    AgentSession, Cursor, Event, EventLog, EventStream, Message, SessionId, async_trait,
};
use anyhow::{Context, Result, bail, ensure};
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
        auth::access(&client)
    })
    .await?
}

pub async fn connect() -> Result<Box<dyn AgentSession>> {
    let http = Client::builder()
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let catalog: Value = http
        .get("https://api.openai.com/v1/models")
        .bearer_auth(token().await?)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let model = catalog["models"]
        .as_array()
        .context("Missing model catalog")?
        .iter()
        .find(|m| m["visibility"] == "list")
        .and_then(|m| m["slug"].as_str())
        .context("No visible model")?
        .to_owned();
    Ok(Box::new(OpenAi {
        http,
        model,
        log: EventLog::new(uuid::Uuid::new_v4().to_string()),
        state: Default::default(),
    }))
}

struct OpenAi {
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
impl AgentSession for OpenAi {
    fn id(&self) -> SessionId {
        self.log.id()
    }

    fn subscribe(&self, after: Option<Cursor>) -> Result<EventStream> {
        self.log.subscribe(after)
    }

    async fn send(&self, messages: Vec<Message>) -> Result<()> {
        ensure!(
            !messages.is_empty() && messages.iter().all(|m| !m.text.trim().is_empty()),
            "Empty input"
        );
        let (cancel, mut cancelled) = watch::channel(false);
        let mut history = {
            let mut state = self.state.lock().unwrap();
            ensure!(state.cancel.is_none(), "Session busy");
            state.cancel = Some(cancel);
            self.log.push(Event::Started);
            state.history.clone()
        };
        history.extend(
            messages
                .into_iter()
                .map(|m| json!({"role":"user","content":m.text})),
        );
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
                response = stream(&http, &model, &history, &log) => Some(response),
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
                Some(Err(e)) => log.push(Event::Failed(e.to_string())),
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
    http: &Client,
    model: &str,
    history: &[Value],
    log: &EventLog,
) -> Result<(String, Vec<Value>)> {
    let mut res = http
        .post("https://api.openai.com/v1/responses")
        .bearer_auth(token().await?)
        .json(&json!({"model":model,"store":false,"stream":true,"input":history}))
        .send()
        .await?
        .error_for_status()?;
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
    bail!("OpenAI stream closed before completion")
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
            bail!("OpenAI stream failed: {}", event["type"])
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
        let session = OpenAi {
            http: Client::new(),
            model: "test".into(),
            log: EventLog::new("test".into()),
            state: Default::default(),
        };
        let mut events = session.subscribe(None).unwrap();
        let batch = vec![Message {
            text: "test".into(),
        }];
        session.send(batch.clone()).await.unwrap();
        assert!(session.send(batch).await.is_err());
        session.cancel().await.unwrap();
        assert_eq!(events.recv().await.unwrap().event, Event::Started);
        assert_eq!(events.recv().await.unwrap().event, Event::Cancelled);
        assert!(session.state.lock().unwrap().history.is_empty());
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

    #[tokio::test]
    #[ignore = "uses the signed-in ChatGPT subscription"]
    async fn live_recall() -> Result<()> {
        let session = connect().await?;
        let challenge = uuid::Uuid::new_v4().to_string();
        let mut events = session.subscribe(None)?;
        for (text, expected) in [
            (
                format!(
                    "Remember the following UUID for this chat only: {challenge}. Respond with only the word READY."
                ),
                "READY",
            ),
            (
                "What was the UUID? Respond with only that exact UUID.".into(),
                challenge.as_str(),
            ),
        ] {
            session.send(vec![Message { text }]).await?;
            let mut deltas = String::new();
            let mut answered = false;
            ensure!(events.recv().await.context("Closed")?.event == Event::Started);
            loop {
                let record = tokio::time::timeout(TIMEOUT, events.recv())
                    .await?
                    .context("Closed")?;
                match record.event {
                    Event::TextDelta(s) if !answered => deltas.push_str(&s),
                    Event::Answer(s) if !answered => {
                        ensure!(s.trim() == expected, "Unexpected answer");
                        ensure!(s == deltas, "Missing or inconsistent streaming");
                        answered = true;
                    }
                    Event::Finished if answered => break,
                    Event::Failed(reason) => bail!("Request failed: {reason}"),
                    _ => bail!("Unexpected event sequence"),
                }
            }
        }
        Ok(())
    }
}

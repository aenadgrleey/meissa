//! OpenAI Responses over WebSocket. Each provider owns a bounded pool.
mod agent;
mod error;
mod websocket;
use dialog_segment::ProviderError;
pub use error::classify_openai;
pub use websocket::{Access, Provider};

use anyhow::{Context, Result, bail, ensure};
use dialog_segment::Provider as _;
use dialog_segment::{
    DialogSegment, DialogSegmentId, Event, EventLog, Message, OpenSegment, OpenedSegment,
    async_trait,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

const TIMEOUT: Duration = Duration::from_secs(120);

pub const DEFAULT_MODEL: &str = "gpt-6.3-astra";

/// Convenience entry point for a fresh standalone segment.
pub async fn connect() -> Result<OpenedSegment> {
    Ok(Provider::chatgpt()
        .open(OpenSegment {
            segment_id: uuid::Uuid::new_v4(),
            checkpoint: None,
            context: Default::default(),
        })
        .await?)
}

struct OpenAi {
    prompt: String,
    endpoint: websocket::Endpoint,
    model: String,
    log: EventLog,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    history: Vec<Value>,
    cancel: Option<watch::Sender<bool>>,
    connection: Option<websocket::Connection>,
    sent_prompt: bool,
}

#[async_trait]
impl DialogSegment for OpenAi {
    fn id(&self) -> DialogSegmentId {
        self.log.id()
    }

    async fn send(&self, messages: Vec<Message>) -> Result<()> {
        self.start(messages, None)
    }

    async fn send_with_exec(
        &self,
        messages: Vec<Message>,
        exec: Arc<dyn dialog_segment::Exec>,
    ) -> Result<()> {
        self.start(messages, Some(exec))
    }

    async fn cancel(&self) -> Result<()> {
        if let Some(cancel) = &self.state.lock().unwrap().cancel {
            cancel.send_replace(true);
        }
        Ok(())
    }
}

impl OpenAi {
    fn start(
        &self,
        mut messages: Vec<Message>,
        exec: Option<Arc<dyn dialog_segment::Exec>>,
    ) -> Result<()> {
        let (cancel, mut cancelled) = watch::channel(false);
        let (mut history, connection, sent_prompt) = {
            let mut state = self.state.lock().unwrap();
            ensure!(state.cancel.is_none(), "Segment busy");
            self.log.validate_batch(&messages)?;
            state.cancel = Some(cancel);
            self.log.push(Event::Started);
            for m in &messages {
                self.log.push(Event::Accepted(m.clone()));
            }
            (
                std::mem::take(&mut state.history),
                state.connection.take(),
                state.sent_prompt,
            )
        };
        let start = history.len();
        if !sent_prompt && !self.prompt.is_empty() {
            messages[0].text = format!("{}\nCurrent message: {}", self.prompt, messages[0].text);
        }
        history.extend(
            messages
                .into_iter()
                .map(|m| json!({"role":"user","content":m.text})),
        );
        let (endpoint, model, log, state) = (
            self.endpoint.clone(),
            self.model.clone(),
            self.log.clone(),
            self.state.clone(),
        );
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = cancelled.changed() => None,
                response = agent::run(endpoint, connection, &model, &mut history, start, &log, exec) => Some(response),
            };
            let mut state = state.lock().unwrap();
            state.cancel = None;
            if *cancelled.borrow() || !matches!(&result, Some(Ok(_))) {
                history.truncate(start);
            }
            state.history = history;
            if *cancelled.borrow() {
                log.push(Event::Cancelled);
                return;
            }
            match result {
                Some(Ok((answer, connection))) => {
                    state.connection = Some(connection);
                    state.sent_prompt = true;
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
            ensure!(
                !answer.is_empty() || output.iter().any(|v| v["type"] == "function_call"),
                "No answer or tool call in completed response"
            );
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
            endpoint: websocket::Endpoint::Loopback(1),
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

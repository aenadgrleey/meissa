//! A text-only Responses driver. Each provider instance owns a bounded pool.
//! Single-connection probes use Transport directly.
mod pool;
pub use pool::Provider;
mod transport;

use anyhow::{Context, Result, ensure};
use dialog_segment::{DialogSegment, DialogSegmentId, Event, EventLog, Message, async_trait};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;
use uuid::Uuid;

pub struct Transport {
    commands: mpsc::UnboundedSender<Command>,
    segments: Mutex<HashMap<DialogSegmentId, Arc<Lane>>>,
}

impl Transport {
    /// Construct this inside a Tokio runtime. Authentication is lazy.
    pub fn chatgpt(model: impl Into<String>) -> Self {
        Self::start(transport::Endpoint::ChatGpt { named: false }, model.into())
    }

    pub fn chatgpt_profile(model: impl Into<String>, profile: String) -> Self {
        Self::start(transport::Endpoint::Profile(profile), model.into())
    }

    #[cfg(feature = "loopback")]
    pub fn loopback(port: u16) -> Self {
        Self::start(transport::Endpoint::Single(port), "fake".into())
    }

    /// Experimental multiplexing. The tested ChatGPT plan rejected named streams.
    pub fn chatgpt_named(model: impl Into<String>) -> Self {
        Self::start(transport::Endpoint::ChatGpt { named: true }, model.into())
    }

    fn start(endpoint: transport::Endpoint, model: String) -> Self {
        let (commands, rx) = mpsc::unbounded_channel();
        tokio::spawn(transport::run(endpoint, model, rx));
        Self {
            commands,
            segments: Mutex::default(),
        }
    }

    pub fn create(&self) -> Segment {
        self.from_text_history(&[])
    }

    /// Rebuild message roles when no connection-local continuation is available.
    pub fn from_text_history(&self, pairs: &[(Vec<String>, String)]) -> Segment {
        let mut history = Vec::new();
        for (batch, answer) in pairs {
            history.extend(
                batch
                    .iter()
                    .map(|text| serde_json::json!({"role":"user","content":text})),
            );
            history.push(serde_json::json!({"role":"assistant","content":answer}));
        }
        let id = Uuid::new_v4().to_string();
        let lane = Arc::new(Lane {
            log: EventLog::new(id.clone()),
            state: Mutex::new(State {
                history,
                ..Default::default()
            }),
        });
        self.segments.lock().unwrap().insert(id, lane.clone());
        Segment {
            commands: self.commands.clone(),
            lane,
        }
    }

    pub fn resume(&self, id: &str) -> Result<Segment> {
        let lane = self
            .segments
            .lock()
            .unwrap()
            .get(id)
            .context("Unknown segment")?
            .clone();
        Ok(Segment {
            commands: self.commands.clone(),
            lane,
        })
    }
}

pub struct Segment {
    commands: mpsc::UnboundedSender<Command>,
    lane: Arc<Lane>,
}

struct Lane {
    log: EventLog,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    active: Option<Uuid>,
    history: Vec<Value>,
    link: Option<Link>,
}

struct Link {
    connection: Uuid,
    stream: Uuid,
    response: String,
    #[cfg(test)]
    incremental: bool,
}

enum Command {
    Submit {
        lane: Arc<Lane>,
        request: Uuid,
        messages: Vec<Message>,
    },
    Cancel(Uuid),
}

#[async_trait]
impl DialogSegment for Segment {
    fn id(&self) -> DialogSegmentId {
        self.lane.log.id()
    }

    async fn send(&self, messages: Vec<Message>) -> Result<()> {
        let mut state = self.lane.state.lock().unwrap();
        ensure!(state.active.is_none(), "Segment busy");
        self.lane.log.validate_batch(&messages)?;
        let request = Uuid::new_v4();
        state.active = Some(request);
        self.lane.log.push(Event::Started);
        for message in &messages {
            self.lane.log.push(Event::Accepted(message.clone()));
        }
        if self
            .commands
            .send(Command::Submit {
                lane: self.lane.clone(),
                request,
                messages,
            })
            .is_err()
        {
            state.active = None;
            self.lane
                .log
                .push(Event::Failed(dialog_segment::ProviderError::Unavailable));
        }
        Ok(())
    }

    async fn cancel(&self) -> Result<()> {
        if let Some(request) = self.lane.state.lock().unwrap().active {
            self.commands
                .send(Command::Cancel(request))
                .map_err(|_| anyhow::anyhow!("Transport stopped"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

//! Shared session contract. A cursor is a bookmark, never a delivery receipt.
use anyhow::{Context, Result, ensure};
pub use async_trait::async_trait;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use uuid::Uuid;

pub type SessionId = String;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub id: Uuid,
    pub text: String,
}

impl Message {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            text: text.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cursor(String);

impl Cursor {
    pub fn from_saved(value: String) -> Self {
        Self(value)
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Started,
    Accepted(Message),
    TextDelta(String),
    Answer(String),
    Finished,
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// Only accepted messages and final answers can be replayed.
    pub cursor: Option<Cursor>,
    pub event: Event,
}

#[async_trait]
pub trait AgentSession: Send + Sync {
    fn id(&self) -> SessionId;
    /// Submit one nonempty batch. Wait for Finished, Cancelled or Failed
    /// on the subscription before submitting another batch.
    async fn send(&self, messages: Vec<Message>) -> Result<()>;
    async fn cancel(&self) -> Result<()>;
    /// Replay strictly after a session-local cursor, then follow live.
    /// None starts at the beginning. Unknown cursors are rejected.
    fn subscribe(&self, after: Option<Cursor>) -> Result<EventStream>;
}

#[derive(Default)]
struct State {
    history: Vec<Record>,
    positions: HashMap<Cursor, usize>,
    subscribers: Vec<mpsc::UnboundedSender<Record>>,
}

#[derive(Clone)]
pub struct EventLog {
    id: SessionId,
    state: Arc<Mutex<State>>,
}

pub type EventStream = mpsc::UnboundedReceiver<Record>;

impl EventLog {
    pub fn new(id: SessionId) -> Self {
        Self {
            id,
            state: Default::default(),
        }
    }

    pub fn id(&self) -> SessionId {
        self.id.clone()
    }

    pub fn contains(&self, id: Uuid) -> bool {
        let key = Cursor(format!("{}:{id}", self.id));
        self.state.lock().unwrap().positions.contains_key(&key)
    }

    /// Reject the entire batch before a provider can observe any of it.
    pub fn validate_batch(&self, messages: &[Message]) -> Result<()> {
        ensure!(!messages.is_empty(), "Empty input");
        let mut seen = HashSet::new();
        for message in messages {
            ensure!(!message.text.trim().is_empty(), "Blank input");
            ensure!(
                seen.insert(message.id) && !self.contains(message.id),
                "Duplicate input ID"
            );
        }
        Ok(())
    }

    pub fn push(&self, event: Event) {
        let key = match &event {
            Event::Accepted(message) => Some(message.id),
            Event::Answer(_) => Some(Uuid::new_v4()),
            _ => None,
        };
        self.publish(event, key);
    }

    pub fn answer(&self, id: Uuid, text: String) {
        self.publish(Event::Answer(text), Some(id));
    }

    fn publish(&self, event: Event, key: Option<Uuid>) {
        let cursor = key.map(|id| Cursor(format!("{}:{id}", self.id)));
        let mut state = self.state.lock().unwrap();
        let record = Record { cursor, event };
        if let Some(cursor) = &record.cursor {
            let next = state.history.len() + 1;
            if let std::collections::hash_map::Entry::Vacant(entry) =
                state.positions.entry(cursor.clone())
            {
                entry.insert(next);
                state.history.push(record.clone());
            } else {
                return;
            }
        }
        state
            .subscribers
            .retain(|tx| tx.send(record.clone()).is_ok());
    }

    pub fn subscribe(&self, after: Option<Cursor>) -> Result<EventStream> {
        // Register under the same lock as replay. No publisher can slip between them.
        let mut state = self.state.lock().unwrap();
        let start = match after {
            None => 0,
            Some(c) => *state.positions.get(&c).context("Unknown session cursor")?,
        };
        let (tx, rx) = mpsc::unbounded_channel();
        for record in &state.history[start..] {
            ensure!(tx.send(record.clone()).is_ok(), "Subscription closed");
        }
        state.subscribers.push(tx);
        Ok(rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn replay_skips_transient_events_and_then_follows_live() {
        let log = EventLog::new("one".into());
        let mut live = log.subscribe(None).unwrap();
        log.push(Event::Started);
        log.push(Event::Accepted(Message::new("hello")));
        assert!(live.recv().await.unwrap().cursor.is_none());
        let cursor = live.recv().await.unwrap().cursor.unwrap();
        log.push(Event::TextDelta("ok".into()));
        let id = Uuid::new_v4();
        log.answer(id, "ok".into());
        log.push(Event::Finished);
        let mut replay = log
            .subscribe(Some(Cursor::from_saved(cursor.as_str().into())))
            .unwrap();
        log.answer(id, "ok".into());
        log.push(Event::Started);
        drop(log);
        assert_eq!(
            replay.recv().await.unwrap().event,
            Event::Answer("ok".into())
        );
        assert_eq!(replay.recv().await.unwrap().event, Event::Started);
        assert!(replay.recv().await.is_none());
    }

    #[test]
    fn batch_identity_is_independent_of_text() {
        let log = EventLog::new("s".into());
        let first = Message::new("a");
        let mut edited = first.clone();
        edited.text = "different".into();
        assert!(
            log.validate_batch(&[first.clone(), Message::new("a")])
                .is_ok()
        );
        assert!(
            log.validate_batch(&[first.clone(), edited.clone()])
                .is_err()
        );
        log.push(Event::Accepted(first));
        assert!(log.validate_batch(&[edited]).is_err());
    }

    #[tokio::test]
    async fn subscribing_during_publication_never_loses_or_duplicates_a_record() {
        let log = EventLog::new("s".into());
        let writer = log.clone();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let start = barrier.clone();
        let handle = std::thread::spawn(move || {
            start.wait();
            for n in 0..500 {
                writer.push(Event::Answer(n.to_string()));
            }
        });
        barrier.wait();
        let mut stream = log.subscribe(None).unwrap();
        handle.join().unwrap();
        drop(log);
        for n in 0..500 {
            assert_eq!(
                stream.recv().await.unwrap().event,
                Event::Answer(n.to_string())
            );
        }
        assert!(stream.recv().await.is_none());
    }

    #[test]
    fn rejects_foreign_and_missing_cursors() {
        let log = EventLog::new("one".into());
        let other = EventLog::new("two".into());
        let id = Uuid::new_v4();
        for l in [&log, &other] {
            l.answer(id, "same".into());
        }
        let cursor = other.subscribe(None).unwrap().try_recv().unwrap().cursor;
        assert!(log.subscribe(cursor).is_err());
        assert!(
            log.subscribe(Some(Cursor::from_saved("unknown".into())))
                .is_err()
        );
    }
}

//! Machine session contract and in-memory event log.
use anyhow::{Result, ensure};
pub use async_trait::async_trait;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

pub type SessionId = String;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub session: SessionId,
    pub position: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Started,
    TextDelta(String),
    Answer(String),
    Finished,
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub cursor: Cursor,
    pub event: Event,
}

#[async_trait]
pub trait AgentSession: Send + Sync {
    fn id(&self) -> SessionId;
    /// Submit one nonempty batch. Wait for Finished, Cancelled or Failed
    /// on the subscription before submitting another batch.
    async fn send(&self, messages: Vec<Message>) -> Result<()>;
    /// Request cancellation of the active batch. Idle sessions ignore it.
    async fn cancel(&self) -> Result<()>;
    /// Replay events strictly after a session-local cursor, then follow live.
    /// None starts at the beginning. Unknown cursors are rejected.
    fn subscribe(&self, after: Option<Cursor>) -> Result<EventStream>;
}

/// The log is authoritative for this process only. The watch channel wakes
/// readers; it never carries the events, so coalesced notifications lose nothing.
#[derive(Clone)]
pub struct EventLog {
    id: SessionId,
    events: Arc<Mutex<Vec<Event>>>,
    changed: watch::Sender<()>,
}

impl EventLog {
    pub fn new(id: SessionId) -> Self {
        Self {
            id,
            events: Default::default(),
            changed: watch::channel(()).0,
        }
    }

    pub fn id(&self) -> SessionId {
        self.id.clone()
    }

    pub fn push(&self, event: Event) {
        self.events.lock().unwrap().push(event);
        self.changed.send_replace(());
    }

    pub fn subscribe(&self, after: Option<Cursor>) -> Result<EventStream> {
        let changed = self.changed.subscribe();
        let position = match after {
            Some(c) => {
                ensure!(
                    c.session == self.id
                        && (1..=self.events.lock().unwrap().len()).contains(&c.position),
                    "Unknown session cursor"
                );
                c.position
            }
            None => 0,
        };
        Ok(EventStream {
            id: self.id(),
            events: self.events.clone(),
            changed,
            position,
        })
    }
}

pub struct EventStream {
    id: SessionId,
    events: Arc<Mutex<Vec<Event>>>,
    changed: watch::Receiver<()>,
    position: usize,
}

impl EventStream {
    pub async fn recv(&mut self) -> Option<Record> {
        loop {
            if let Some(event) = self.events.lock().unwrap().get(self.position).cloned() {
                self.position += 1;
                return Some(Record {
                    cursor: Cursor {
                        session: self.id.clone(),
                        position: self.position,
                    },
                    event,
                });
            }
            self.changed.changed().await.ok()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn replay_and_live_share_a_cursor() {
        let log = EventLog::new("one".into());
        log.push(Event::Started);
        let mut first = log.subscribe(None).unwrap();
        let cursor = first.recv().await.unwrap().cursor;
        drop(first);
        log.push(Event::TextDelta("ok".into()));
        let mut resumed = log.subscribe(Some(cursor)).unwrap();
        log.push(Event::Answer("ok".into()));
        log.push(Event::Finished);
        drop(log);
        for position in 2..=4 {
            assert_eq!(resumed.recv().await.unwrap().cursor.position, position);
        }
        assert!(resumed.recv().await.is_none());
    }

    #[test]
    fn rejects_foreign_and_missing_cursors() {
        let log = EventLog::new("one".into());
        log.push(Event::Started);
        for (id, position) in [("two", 1), ("one", 0), ("one", 2)] {
            assert!(
                log.subscribe(Some(Cursor {
                    session: id.into(),
                    position
                }))
                .is_err()
            );
        }
    }
}

#[cfg(test)]
mod live_delivery {
    use super::*;
    use tokio::time::{Duration, timeout};

    #[tokio::test]
    async fn a_waiting_subscriber_and_a_slow_one_see_the_same_events() {
        let log = EventLog::new("s".into());
        let mut fast = log.subscribe(None).unwrap();
        let mut slow = log.subscribe(None).unwrap();
        let producer = tokio::spawn(async move {
            tokio::task::yield_now().await;
            log.push(Event::Started);
            for i in 1..=1000 {
                log.push(Event::TextDelta(i.to_string()));
            }
            log.push(Event::Finished);
        });
        timeout(Duration::from_secs(2), async {
            let mut count = 0;
            while let Some(event) = fast.recv().await {
                count += 1;
                assert_eq!(event.cursor.position, count);
                assert_eq!(slow.recv().await.unwrap(), event);
            }
            assert_eq!(count, 1002);
        })
        .await
        .unwrap();
        producer.await.unwrap();
    }
}

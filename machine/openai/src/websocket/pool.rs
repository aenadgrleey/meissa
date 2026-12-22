use super::Endpoint;
use crate::OpenAi;
use anyhow::{Result, ensure};
use dialog_segment::EventLog;
use dialog_segment::{
    Cursor, DialogSegment, Message, OpenSegment, OpenedSegment, ProviderError, async_trait,
};
use std::{
    collections::{HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::Instant,
};
use uuid::Uuid;

/// One instance per registered provider. A segment ID is local to that instance.
pub struct Provider {
    endpoint: Endpoint,
    model: String,
    pool: Arc<Pool>,
}

struct Pool {
    slots: Arc<Semaphore>,
    capacity: usize,
    ttl: Duration,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    active: HashSet<Uuid>,
    idle: VecDeque<Idle>,
    reaping: bool,
}

struct Idle {
    id: Uuid,
    cursor: Cursor,
    segment: OpenAi,
    expires: Instant,
}

impl State {
    fn expire(&mut self) {
        let now = Instant::now();
        while self.idle.front().is_some_and(|entry| entry.expires <= now) {
            self.idle.pop_front();
        }
    }
}

impl Provider {
    pub fn managed(
        model: String,
        access: impl Fn() -> Result<super::Access> + Send + Sync + 'static,
        allowed: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        Self::with_endpoint(
            Endpoint::Managed {
                access: Arc::new(access),
                allowed: Arc::new(allowed),
            },
            model,
        )
    }

    pub fn chatgpt() -> Self {
        Self::new(crate::DEFAULT_MODEL, None)
    }

    /// A named registration is selected only when the caller supplies an account label.
    pub fn new(model: impl Into<String>, account: Option<String>) -> Self {
        let endpoint = Endpoint::ChatGpt(account);
        Self::with_endpoint(endpoint, model.into())
    }

    #[cfg(any(test, feature = "local-test-server"))]
    pub fn loopback(port: u16) -> Self {
        Self::with_endpoint(Endpoint::Loopback(port), "fake".into())
    }

    fn with_endpoint(endpoint: Endpoint, model: String) -> Self {
        Self {
            endpoint,
            model,
            pool: Pool::new(4, Duration::from_secs(60)),
        }
    }

    /// Wait for capacity before staging a send. Only reuse an exact checkpoint.
    async fn checkout(
        &self,
        id: Uuid,
        checkpoint: Option<(&str, &Cursor)>,
        history: &[(Vec<String>, String)],
    ) -> Result<Lease> {
        let permit = self.pool.slots.clone().acquire_owned().await?;
        let cached = {
            let mut state = self.pool.state.lock().unwrap();
            ensure!(state.active.insert(id), "Segment already active");
            state.expire();
            let slot = state.idle.iter().position(|entry| entry.id == id);
            let cached = slot.and_then(|i| state.idle.remove(i));
            if state.active.len() + state.idle.len() > self.pool.capacity {
                state.idle.pop_front();
            }
            cached.filter(|entry| {
                checkpoint.is_some_and(|(native, cursor)| {
                    entry.segment.id() == native && &entry.cursor == cursor
                })
            })
        };
        let resumed = cached.is_some();
        let segment = match cached {
            Some(entry) => entry.segment,
            None => {
                let mut items = Vec::new();
                for (batch, answer) in history {
                    items.extend(
                        batch
                            .iter()
                            .map(|text| serde_json::json!({"role":"user","content":text})),
                    );
                    items.push(serde_json::json!({"role":"assistant","content":answer}));
                }
                OpenAi {
                    prompt: String::new(),
                    endpoint: self.endpoint.clone(),
                    model: self.model.clone(),
                    log: EventLog::new(Uuid::new_v4().to_string()),
                    state: Arc::new(Mutex::new(crate::State {
                        history: items,
                        ..Default::default()
                    })),
                }
            }
        };
        Ok(Lease {
            pool: self.pool.clone(),
            id,
            segment: Some(segment),
            resumed,
            _permit: permit,
        })
    }
}

impl Pool {
    fn new(capacity: usize, ttl: Duration) -> Arc<Self> {
        Arc::new(Self {
            slots: Arc::new(Semaphore::new(capacity)),
            capacity,
            ttl,
            state: Mutex::default(),
        })
    }

    // One timer per nonempty pool. Sleeping must not extend the provider's lifetime.
    fn start_reaper(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(pool) = weak.upgrade() {
                let deadline = {
                    let mut state = pool.state.lock().unwrap();
                    state.expire();
                    let Some(first) = state.idle.front() else {
                        state.reaping = false;
                        break;
                    };
                    first.expires
                };
                drop(pool);
                tokio::time::sleep_until(deadline).await;
            }
        });
    }
}

/// Dropping an unfinished lease discards its connection and releases the slot.
struct Lease {
    pool: Arc<Pool>,
    id: Uuid,
    segment: Option<OpenAi>,
    resumed: bool,
    _permit: OwnedSemaphorePermit,
}

impl Lease {
    fn segment(&self) -> &OpenAi {
        self.segment.as_ref().unwrap()
    }

    fn resumed(&self) -> bool {
        self.resumed
    }

    /// Called after Finished for segments which can receive another batch.
    fn finish(&mut self, cursor: Cursor) {
        let mut state = self.pool.state.lock().unwrap();
        state.active.remove(&self.id);
        state.idle.push_back(Idle {
            id: self.id,
            cursor,
            segment: self.segment.take().unwrap(),
            expires: Instant::now() + self.pool.ttl,
        });
        if !state.reaping {
            state.reaping = true;
            self.pool.start_reaper();
        }
    }
}

#[async_trait]
impl dialog_segment::Provider for Provider {
    async fn open(&self, request: OpenSegment<'_>) -> Result<OpenedSegment, ProviderError> {
        let saved = match request.checkpoint {
            Some(c) if c.pending => return Err(ProviderError::DeliveryUnknown),
            Some(c) => Some((c.native_id, c.cursor.ok_or(ProviderError::DeliveryUnknown)?)),
            None => None,
        };
        let mut lease = self
            .checkout(request.segment_id, saved, request.context.history)
            .await
            .map_err(|_| ProviderError::Unavailable)?;
        lease.segment.as_mut().unwrap().model =
            request.context.model.unwrap_or(&self.model).to_owned();
        let after = if lease.resumed() {
            saved.map(|(_, cursor)| cursor.clone())
        } else {
            lease.segment.as_mut().unwrap().prompt = request.context.initial_prompt();
            None
        };
        let events = lease
            .segment()
            .log
            .subscribe(after)
            .map_err(|_| ProviderError::DeliveryUnknown)?;
        Ok(OpenedSegment {
            segment: Box::new(lease),
            events,
        })
    }
}

#[async_trait]
impl DialogSegment for Lease {
    fn id(&self) -> String {
        self.segment().id()
    }

    async fn send(&self, messages: Vec<Message>) -> Result<()> {
        self.segment().send(messages).await
    }
    async fn send_with_exec(
        &self,
        messages: Vec<Message>,
        exec: Arc<dyn dialog_segment::Exec>,
    ) -> Result<()> {
        self.segment().send_with_exec(messages, exec).await
    }
    async fn cancel(&self) -> Result<()> {
        self.segment().cancel().await
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let Some(segment) = &self.segment else { return };
        let cursor = {
            let state = segment.state.lock().unwrap();
            if let Some(cancel) = &state.cancel {
                cancel.send_replace(true);
                None
            } else if state.connection.is_some() {
                segment.log.last_cursor()
            } else {
                None
            }
        };
        if let Some(cursor) = cursor {
            self.finish(cursor);
        } else {
            self.pool.state.lock().unwrap().active.remove(&self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    fn instance(capacity: usize, ttl: Duration) -> Provider {
        let mut p = Provider::loopback(1);
        p.pool = Pool::new(capacity, ttl);
        p
    }

    // Cache tests never call send. The Machine test exercises the wire protocol.
    async fn park(p: &Provider, id: Uuid) -> Result<(String, Cursor)> {
        let mut lease = p.checkout(id, None, &[]).await?;
        let native = lease.segment().id();
        let cursor = Cursor::from_saved(Uuid::new_v4().to_string());
        lease.finish(cursor.clone());
        Ok((native, cursor))
    }

    #[tokio::test]
    async fn requires_matching_instance_native_id_and_cursor() -> Result<()> {
        let p = Provider::loopback(1);
        let other = Provider::loopback(1);
        let id = Uuid::new_v4();
        let (native, cursor) = park(&p, id).await?;
        let saved = Some((native.as_str(), &cursor));
        assert!(!other.checkout(id, saved, &[]).await?.resumed());
        assert!(
            !p.checkout(id, Some(("other", &cursor)), &[])
                .await?
                .resumed()
        );
        let (native, _) = park(&p, id).await?;
        assert!(
            !p.checkout(id, Some((&native, &cursor)), &[])
                .await?
                .resumed()
        );
        Ok(())
    }

    #[tokio::test]
    async fn evicts_only_least_recently_used_idle_segment() -> Result<()> {
        let p = instance(2, Duration::from_secs(60));
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let (na, ca) = park(&p, a).await?;
        let (nb, cb) = park(&p, b).await?;
        let mut warm = p.checkout(a, Some((&na, &ca)), &[]).await?;
        assert!(warm.resumed());
        warm.finish(ca.clone());
        drop(warm);
        let active = p.checkout(c, None, &[]).await?;
        let a_again = p.checkout(a, Some((&na, &ca)), &[]).await?;
        assert!(a_again.resumed());
        assert!(
            timeout(
                Duration::from_millis(20),
                p.checkout(b, Some((&nb, &cb)), &[])
            )
            .await
            .is_err()
        );
        drop(active);
        let b_again =
            timeout(Duration::from_secs(1), p.checkout(b, Some((&nb, &cb)), &[])).await??;
        assert!(!b_again.resumed());
        drop((a_again, b_again));
        assert_eq!(p.pool.slots.available_permits(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn expires_idle_connections_without_a_new_request() -> Result<()> {
        let p = instance(1, Duration::from_millis(20));
        let id = Uuid::new_v4();
        let (native, cursor) = park(&p, id).await?;
        timeout(Duration::from_secs(2), async {
            while !p.pool.state.lock().unwrap().idle.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        assert!(
            !p.checkout(id, Some((&native, &cursor)), &[])
                .await?
                .resumed()
        );
        Ok(())
    }
}

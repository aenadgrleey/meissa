//! The same client serves the CLI, an agent program and a window's own buttons.
use crate::{Action, CallError, CallResult, Code, Frame, Target, parse, split, window};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{mpsc, oneshot},
};

const TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Pending {
    next: u64,
    closed: bool,
    calls: HashMap<u64, oneshot::Sender<CallResult>>,
}

#[derive(Clone)]
pub struct Meissa {
    out: mpsc::UnboundedSender<Frame>,
    pending: Arc<Mutex<Pending>>,
}

/// A call addressed to this window.
pub struct Incoming {
    pub method: String,
    pub args: Value,
    id: u64,
    out: mpsc::UnboundedSender<Frame>,
}

impl Incoming {
    pub fn reply(self, result: CallResult) {
        let _ = self.out.send(Frame::Reply {
            id: self.id,
            result,
        });
    }
}

/// An address plus a connection. Nothing in it depends on the active window.
#[derive(Clone)]
pub struct Handle {
    meissa: Meissa,
    target: Target,
}

impl Meissa {
    pub async fn connect(path: &Path) -> Result<Self> {
        Ok(Self::start(path).await?.0)
    }

    /// Open a window and receive the calls addressed to it.
    pub async fn open_window(
        path: &Path,
        name: &str,
        actions: Vec<Action>,
    ) -> Result<(Self, String, mpsc::UnboundedReceiver<Incoming>)> {
        let (meissa, calls) = Self::start(path).await?;
        let args = json!({ "name": name, "actions": actions });
        let opened = meissa.machine().call("remotes.open", args).await?;
        let id = opened["id"]
            .as_str()
            .context("Missing window ID")?
            .to_owned();
        Ok((meissa, id, calls))
    }

    async fn start(path: &Path) -> Result<(Self, mpsc::UnboundedReceiver<Incoming>)> {
        let stream = UnixStream::connect(path).await.with_context(|| {
            format!(
                "No spike Machine at {}. Run: meissa-spike serve",
                path.display()
            )
        })?;
        let (read, mut write) = stream.into_split();
        let (out, mut frames) = mpsc::unbounded_channel::<Frame>();
        let (calls, incoming) = mpsc::unbounded_channel();
        let pending = Arc::new(Mutex::new(Pending::default()));
        tokio::spawn(async move {
            while let Some(frame) = frames.recv().await {
                let line = serde_json::to_string(&frame).unwrap() + "\n";
                if write.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        let waiting = pending.clone();
        let replies = out.downgrade();
        tokio::spawn(async move {
            let mut lines = BufReader::new(read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                match serde_json::from_str(&line) {
                    Ok(Frame::Reply { id, result }) => {
                        if let Some(call) = waiting.lock().unwrap().calls.remove(&id) {
                            let _ = call.send(result);
                        }
                    }
                    Ok(Frame::Call {
                        id, method, args, ..
                    }) => {
                        let Some(out) = replies.upgrade() else { break };
                        let _ = calls.send(Incoming {
                            method,
                            args,
                            id,
                            out,
                        });
                    }
                    Err(_) => break,
                }
            }
            // Dropping the senders wakes every caller with an unknown outcome.
            let mut waiting = waiting.lock().unwrap();
            waiting.closed = true;
            waiting.calls.clear();
        });
        Ok((Self { out, pending }, incoming))
    }

    /// An address saved earlier. It still names one exact window.
    pub fn handle(&self, target: Target) -> Handle {
        Handle {
            meissa: self.clone(),
            target,
        }
    }

    pub fn machine(&self) -> Handle {
        Handle {
            meissa: self.clone(),
            target: Target::Machine,
        }
    }

    /// Resolve a name once. If that window closes and another takes its name,
    /// this handle fails instead of controlling the new one.
    pub async fn remote(&self, name: &str) -> Result<Handle, CallError> {
        let found = self
            .machine()
            .call("remotes.describe", json!({ "remote": name }))
            .await?;
        let id = found["id"].as_str().unwrap_or(name).to_owned();
        Ok(Handle {
            meissa: self.clone(),
            target: Target::Remote(id),
        })
    }
}

impl Handle {
    pub fn target(&self) -> &Target {
        &self.target
    }

    pub async fn describe(&self) -> CallResult {
        match &self.target {
            Target::Machine => self.call("machine.describe", json!({})).await,
            Target::Remote(id) => {
                let args = json!({ "remote": id });
                self.meissa.machine().call("remotes.describe", args).await
            }
        }
    }

    pub async fn catalog(&self) -> Result<Vec<Action>> {
        Ok(serde_json::from_value(
            self.describe().await?["actions"].take(),
        )?)
    }

    /// Send a window a typed action. `call` is for names known only at run time.
    pub async fn send(&self, action: window::Action) -> Result<(), CallError> {
        let (method, args) = split(&action);
        self.call(&method, args).await.map(drop)
    }

    /// What this window shows now.
    pub async fn state(&self) -> Result<window::Shared, CallError> {
        parse(self.call("state", json!({})).await?)
    }

    /// Never retries. A lost reply does not prove that nothing happened.
    pub async fn call(&self, method: &str, args: Value) -> CallResult {
        let unknown = |text: &str| CallError::new(Code::OutcomeUnknown, text);
        let (done, reply) = oneshot::channel();
        let id = {
            let mut pending = self.meissa.pending.lock().unwrap();
            if pending.closed {
                return Err(CallError::new(
                    Code::UnknownTarget,
                    "Machine is not connected",
                ));
            }
            pending.next += 1;
            let id = pending.next;
            pending.calls.insert(id, done);
            id
        };
        let _ = self.meissa.out.send(Frame::Call {
            id,
            target: self.target.clone(),
            method: method.into(),
            args,
        });
        match tokio::time::timeout(TIMEOUT, reply).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(unknown("Machine disconnected before replying")),
            Err(_) => {
                self.meissa.pending.lock().unwrap().calls.remove(&id);
                Err(unknown("No reply within 60 seconds"))
            }
        }
    }
}

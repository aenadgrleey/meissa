//! Stand-in Machine. It answers its own calls and routes the rest to windows.
use crate::{Action, CallError, CallResult, Code, Frame, Target, parse};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    os::unix::fs::FileTypeExt,
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::mpsc::{self, UnboundedSender},
};

type Out = UnboundedSender<Frame>;

struct Window {
    id: String,
    name: String,
    actions: Vec<Action>,
    out: Out,
}

struct Pending {
    window: u64,
    caller: Out,
    caller_id: u64,
}

impl Pending {
    fn finish(self, result: CallResult) {
        let id = self.caller_id;
        // The caller may have left. The window's effect still stands.
        let _ = self.caller.send(Frame::Reply { id, result });
    }
}

#[derive(Default)]
struct State {
    next: u64,
    /// Keyed by connection, so a window can only edit its own entry.
    windows: BTreeMap<u64, Window>,
    pending: HashMap<u64, Pending>,
    /// Shown to callers. Routing never reads it.
    active: Option<u64>,
}

#[derive(Deserialize)]
struct Open {
    name: String,
    actions: Vec<Action>,
}

#[derive(Deserialize)]
struct SetActions {
    actions: Vec<Action>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Describe {
    remote: String,
}

impl State {
    fn next(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn find(&self, target: &str) -> Result<(u64, &Window), CallError> {
        self.windows
            .iter()
            .find(|(_, w)| w.id == target || w.name == target)
            .map(|(conn, w)| (*conn, w))
            .ok_or_else(|| {
                CallError::new(Code::UnknownTarget, format!("No open window '{target}'"))
            })
    }

    fn own(&mut self, conn: u64) -> Result<&mut Window, CallError> {
        self.windows
            .get_mut(&conn)
            .ok_or_else(|| CallError::new(Code::UnknownTarget, "Open a window first"))
    }

    fn call_machine(&mut self, conn: u64, out: &Out, method: &str, args: Value) -> CallResult {
        Ok(match method {
            "directory.get" => json!({ "dialogs": [
                { "id": "trip", "agent": "writer" },
                { "id": "work", "agent": "reviewer" },
            ]}),
            "remotes.list" => self
                .windows
                .iter()
                .map(|(conn, w)| {
                    json!({ "id": w.id, "name": w.name, "active": self.active == Some(*conn) })
                })
                .collect(),
            "remotes.describe" => {
                let Describe { remote } = parse(args)?;
                let (_, window) = self.find(&remote)?;
                json!({ "id": window.id, "actions": window.actions })
            }
            // The three calls below belong to a window's own connection.
            "remotes.open" => {
                let Open { name, actions } = parse(args)?;
                if name.is_empty() || name.contains('#') {
                    let text = "A window name must be nonempty, without '#'";
                    return Err(CallError::new(Code::InvalidArgs, text));
                }
                if self.windows.contains_key(&conn) || self.find(&name).is_ok() {
                    let text = format!("Window '{name}' is already open");
                    return Err(CallError::new(Code::InvalidArgs, text));
                }
                let id = format!("{name}#{conn}");
                let window = Window { id: id.clone(), name, actions, out: out.clone() };
                self.windows.insert(conn, window);
                self.active = Some(conn);
                json!({ "id": id })
            }
            "remotes.set_actions" => {
                let SetActions { actions } = parse(args)?;
                self.own(conn)?.actions = actions;
                Value::Null
            }
            "remotes.focus" => {
                self.own(conn)?;
                self.active = Some(conn);
                Value::Null
            }
            _ => {
                let text = format!("Machine has no action '{method}'");
                return Err(CallError::new(Code::UnknownAction, text));
            }
        })
    }

    fn receive(&mut self, conn: u64, out: &Out, frame: Frame) {
        match frame {
            Frame::Call {
                id,
                target: Target::Machine,
                method,
                args,
            } => {
                let result = self.call_machine(conn, out, &method, args);
                let _ = out.send(Frame::Reply { id, result });
            }
            Frame::Call {
                id: caller_id,
                target: Target::Remote(name),
                method,
                args,
            } => {
                let (window, window_out, window_id) = match self.find(&name) {
                    Ok((conn, w)) => (conn, w.out.clone(), w.id.clone()),
                    Err(err) => {
                        let _ = out.send(Frame::Reply {
                            id: caller_id,
                            result: Err(err),
                        });
                        return;
                    }
                };
                // Callers number their own requests, so IDs need remapping.
                let id = self.next();
                let pending = Pending {
                    window,
                    caller: out.clone(),
                    caller_id,
                };
                self.pending.insert(id, pending);
                // The window checks its live catalog. A copy here could be old.
                let target = Target::Remote(window_id);
                if window_out
                    .send(Frame::Call {
                        id,
                        target,
                        method,
                        args,
                    })
                    .is_err()
                {
                    self.close(window);
                }
            }
            Frame::Reply { id, result } => {
                if self.pending.get(&id).is_some_and(|p| p.window == conn) {
                    self.pending.remove(&id).unwrap().finish(result);
                }
            }
        }
    }

    fn close(&mut self, conn: u64) {
        let Some(window) = self.windows.remove(&conn) else {
            return;
        };
        if self.active == Some(conn) {
            self.active = None;
        }
        let lost: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, p)| p.window == conn)
            .map(|(id, _)| *id)
            .collect();
        for id in lost {
            let text = format!("Window '{}' closed before replying", window.id);
            let error = CallError::new(Code::OutcomeUnknown, text);
            self.pending.remove(&id).unwrap().finish(Err(error));
        }
    }
}

pub fn describe() -> Value {
    let empty = json!({ "type": "object", "properties": {} });
    json!({ "actions": [
        { "method": "directory.get", "description": "List dialogs", "args": empty },
        { "method": "remotes.list", "description": "List open windows", "args": empty },
        { "method": "remotes.describe", "description": "List the current actions of one window",
          "args": { "type": "object", "required": ["remote"],
                    "properties": { "remote": { "type": "string" } } } },
    ]})
}

pub async fn bind(path: &Path) -> Result<UnixListener> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        ensure!(
            meta.file_type().is_socket(),
            "{} is not a socket",
            path.display()
        );
        ensure!(
            UnixStream::connect(path).await.is_err(),
            "The spike Machine is already running at {}",
            path.display()
        );
        std::fs::remove_file(path)?;
    }
    Ok(UnixListener::bind(path)?)
}

pub async fn serve(listener: UnixListener) -> Result<()> {
    let state = Arc::new(Mutex::new(State::default()));
    loop {
        let (stream, _) = listener.accept().await?;
        let conn = state.lock().unwrap().next();
        tokio::spawn(connection(state.clone(), conn, stream));
    }
}

async fn connection(state: Arc<Mutex<State>>, conn: u64, stream: UnixStream) {
    let (read, mut write) = stream.into_split();
    let (out, mut frames) = mpsc::unbounded_channel::<Frame>();
    let writer = tokio::spawn(async move {
        while let Some(frame) = frames.recv().await {
            let line = serde_json::to_string(&frame).unwrap() + "\n";
            if write.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
    });
    let mut lines = BufReader::new(read).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        match serde_json::from_str(&line) {
            Ok(frame) => state.lock().unwrap().receive(conn, &out, frame),
            Err(err) => {
                eprintln!("Closing connection {conn}: {err}");
                break;
            }
        }
    }
    state.lock().unwrap().close(conn);
    writer.abort();
}

//! Stand-in Machine. It answers its own calls and routes the rest to windows.
use crate::{Action, CallError, CallResult, Code, Frame, NoArgs, Target, parse};
use anyhow::{Result, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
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
    mcp: BTreeMap<String, Mcp>,
    records: Vec<String>,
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

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Describe {
    remote: String,
}

/// The tools outlive the connection, so a saved program still passes its check.
struct Mcp {
    tools: Vec<Action>,
    state: McpState,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum McpState {
    On,
    Off,
    Login,
    /// A new version renamed an argument.
    Changed,
    /// The tool works, but its replies never arrive.
    Lost,
}

#[derive(Deserialize)]
struct Connect {
    server: String,
    state: McpState,
}

#[derive(Serialize, JsonSchema)]
struct Tool {
    name: String,
    description: String,
    state: McpState,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Append {
    text: String,
}

#[derive(Serialize, JsonSchema)]
struct Appended {
    id: usize,
}

#[derive(Serialize, JsonSchema)]
struct Dialog {
    id: String,
    agent: String,
}

#[derive(Serialize, JsonSchema)]
struct Directory {
    dialogs: Vec<Dialog>,
}

#[derive(Serialize, JsonSchema)]
struct Remote {
    id: String,
    name: String,
    active: bool,
}

#[derive(Serialize, JsonSchema)]
struct Catalog {
    id: String,
    actions: Vec<Action>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Translate {
    text: String,
}

/// A program has to handle every state before it passes the type check.
#[derive(Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Translation {
    Done { text: String },
    Unsupported { reason: String },
}

/// Canned phrases stand in for a model.
fn translate(text: &str) -> Translation {
    let known = [
        ("Привет", "Hello"),
        ("Буду в семь", "I'll be there at seven"),
    ];
    match known.iter().find(|(source, _)| *source == text) {
        Some((_, text)) => Translation::Done {
            text: text.to_string(),
        },
        None => Translation::Unsupported {
            reason: format!("No canned translation of {text:?}"),
        },
    }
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
            "directory.get" => {
                let NoArgs {} = parse(args)?;
                let dialog = |id: &str, agent: &str| Dialog {
                    id: id.into(),
                    agent: agent.into(),
                };
                json!(Directory {
                    dialogs: vec![dialog("trip", "writer"), dialog("work", "reviewer")]
                })
            }
            "translator.run" => {
                let Translate { text } = parse(args)?;
                json!(translate(&text))
            }
            "remotes.list" => {
                let NoArgs {} = parse(args)?;
                let remotes = self.windows.iter().map(|(conn, w)| Remote {
                    id: w.id.clone(),
                    name: w.name.clone(),
                    active: self.active == Some(*conn),
                });
                json!(remotes.collect::<Vec<_>>())
            }
            "remotes.describe" => {
                let Describe { remote } = parse(args)?;
                let (_, window) = self.find(&remote)?;
                json!(Catalog {
                    id: window.id.clone(),
                    actions: window.actions.clone()
                })
            }
            "machine.describe" => {
                let mut actions = catalog();
                actions.extend(self.mcp.values().flat_map(|server| server.tools.clone()));
                json!({ "actions": actions })
            }
            "mcp.connect" => {
                let Connect { server, state } = parse(args)?;
                let known = self.mcp.contains_key(&server);
                if state == McpState::Changed || !known {
                    let tools = mcp_tools(&server, state == McpState::Changed)?;
                    self.mcp.insert(server.clone(), Mcp { tools, state });
                }
                self.mcp.get_mut(&server).unwrap().state = state;
                json!({ "server": server, "state": state })
            }
            "tools.list" => {
                let NoArgs {} = parse(args)?;
                let tools = self.mcp.values().flat_map(|server| {
                    server.tools.iter().map(|tool| Tool {
                        name: tool.method.clone(),
                        description: tool.description.clone(),
                        state: server.state,
                    })
                });
                json!(tools.collect::<Vec<_>>())
            }
            "records.append" => {
                let Append { text } = parse(args)?;
                self.records.push(text);
                json!(Appended {
                    id: self.records.len()
                })
            }
            "records.list" => {
                let NoArgs {} = parse(args)?;
                json!(self.records)
            }
            _ if method.starts_with("mcp.") => return self.call_mcp(method, args),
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
                let window = Window {
                    id: id.clone(),
                    name,
                    actions,
                    out: out.clone(),
                };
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

    fn call_mcp(&mut self, method: &str, args: Value) -> CallResult {
        let server = self
            .mcp
            .values()
            .find(|s| s.tools.iter().any(|t| t.method == method));
        let Some(server) = server else {
            let text = format!("No tool '{method}'");
            return Err(CallError::new(Code::UnknownAction, text));
        };
        match server.state {
            McpState::Off => {
                let text = format!("'{method}' is not connected");
                return Err(CallError::new(Code::Unavailable, text));
            }
            McpState::Login => {
                let text = format!("'{method}' needs the user to sign in");
                return Err(CallError::new(Code::NeedsLogin, text));
            }
            McpState::On | McpState::Changed | McpState::Lost => {}
        }
        let lost = server.state == McpState::Lost;
        let result = match method {
            "mcp.calendar.list-events" => json!([{ "title": "Standup", "start": "10:00" }]),
            "mcp.mail.search" => json!([{ "subject": "Invitation: Standup at 10:00" }]),
            "mcp.mail.send" => {
                self.records.push(format!(
                    "mail: {}",
                    args["text"].as_str().unwrap_or_default()
                ));
                json!({ "id": self.records.len() })
            }
            _ => json!({ "stand_in": method, "received": args }),
        };
        if lost {
            let text = format!("'{method}' did not reply");
            return Err(CallError::new(Code::OutcomeUnknown, text));
        }
        Ok(result)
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

/// The built-in calls a program may use. Registration calls stay out.
pub fn catalog() -> Vec<Action> {
    vec![
        Action::new::<NoArgs, Directory>("directory.get", "List dialogs"),
        Action::new::<Translate, Translation>("translator.run", "Translate Russian to English"),
        Action::new::<NoArgs, Vec<Remote>>("remotes.list", "List open windows"),
        Action::new::<Describe, Catalog>("remotes.describe", "List one window's current actions"),
        Action::new::<NoArgs, Vec<Tool>>("tools.list", "List MCP tools and their state"),
        Action::new::<Append, Appended>("records.append", "Save a result for the user"),
        Action::new::<NoArgs, Vec<String>>("records.list", "List saved results"),
    ]
}

/// Definitions as MCP's tools/list returns them. An output schema is optional there.
fn mcp_tools(server: &str, changed: bool) -> Result<Vec<Action>, CallError> {
    let day = if changed { "date" } else { "day" };
    let tools = match server {
        "calendar" => json!([
            { "name": "list-events", "description": "List the events of one day",
              "inputSchema": { "type": "object", "required": [day],
                  "properties": { day: { "type": "string" } } },
              "outputSchema": { "type": "array", "items": { "type": "object",
                  "required": ["title", "start"], "properties": {
                      "title": { "type": "string" }, "start": { "type": "string" } } } } },
            { "name": "create-event", "description": "Create an event",
              "inputSchema": { "type": "object", "required": ["title", "start"], "properties": {
                  "title": { "type": "string" },
                  "start": { "type": "string", "format": "date-time" },
                  "repeat": { "enum": ["daily", "weekly"] } } } },
        ]),
        "mail" => json!([
            { "name": "search", "description": "Search mail",
              "inputSchema": { "type": "object", "required": ["query"],
                  "properties": { "query": { "type": "string" } } },
              "outputSchema": { "type": "array", "items": { "type": "object",
                  "required": ["subject"], "properties": { "subject": { "type": "string" } } } } },
            { "name": "send", "description": "Send a letter",
              "inputSchema": { "type": "object", "required": ["to", "text"], "properties": {
                  "to": { "type": "string" }, "text": { "type": "string" } } } },
        ]),
        "odd" => json!([
            { "name": "ping", "description": "Answer", "inputSchema": { "type": "object" } },
            { "name": "strange", "description": "Uses a schema the generator does not know",
              "inputSchema": { "type": "object", "properties": {
                  "value": { "not": { "type": "string" } } } } },
        ]),
        _ => {
            let text = format!("No stand-in MCP server '{server}'");
            return Err(CallError::new(Code::UnknownTarget, text));
        }
    };
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let tools = tools.as_array().into_iter().flatten().map(|tool| Action {
        method: format!("mcp.{server}.{}", text(&tool["name"])),
        description: text(&tool["description"]),
        args: tool["inputSchema"].clone(),
        // No output schema becomes `unknown`, so a program has to narrow the result.
        result: tool
            .get("outputSchema")
            .cloned()
            .unwrap_or(Value::Bool(true)),
    });
    Ok(tools.collect())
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

//! Loopback Anthropic Messages and OpenAI Responses fixtures.
pub mod openai;
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    ffi::OsString,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};

#[derive(Clone, Default)]
struct Backend {
    release: Arc<Notify>,
    prompts: Arc<Mutex<Vec<String>>>,
}

pub struct ClaudeServer {
    dir: tempfile::TempDir,
    task: JoinHandle<()>,
    state: Backend,
}

impl ClaudeServer {
    pub async fn start() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let address = listener.local_addr()?;
        let state = Backend::default();
        let app = Router::new()
            .route("/v1/messages", post(messages))
            .with_state(state.clone());
        let binary = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|p| p.join("claude"))
            .find(|p| p.is_file())
            .context("Install Claude Code to run its integration tests")?
            .canonicalize()?;
        // exec replaces the shell. Claude itself owns stdin, stdout and the transcript.
        std::os::unix::fs::symlink(binary, dir.path().join("claude-code"))?;
        let launcher = dir.path().join("launch");
        fs::write(
            &launcher,
            format!(
                r#"#!/bin/sh
set -eu
cd -P "$(dirname "$0")"
exec /usr/bin/env -i PATH=/usr/bin:/bin HOME="$PWD" CLAUDE_CONFIG_DIR="$PWD/profile" \
    ANTHROPIC_BASE_URL=http://{address} ANTHROPIC_API_KEY=fixture \
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 DISABLE_AUTOUPDATER=1 \
    CLAUDE_CODE_MAX_RETRIES=0 "$PWD/claude-code" --bare "$@"
"#
            ),
        )?;
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700))?;
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Ok(Self { dir, task, state })
    }
    pub fn path(&self) -> &Path {
        self.dir.path()
    }
    pub fn launcher(&self) -> OsString {
        self.path().join("launch").into_os_string()
    }
    pub fn release(&self) {
        self.state.release.notify_one();
    }
    pub fn prompts(&self) -> Vec<String> {
        self.state.prompts.lock().unwrap().clone()
    }
    pub fn transcript(&self, id: &str) -> Result<PathBuf> {
        ensure!(
            !id.is_empty() && id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-'),
            "Invalid session ID"
        );
        for project in fs::read_dir(self.path().join("profile/projects"))? {
            let file = project?.path().join(format!("{id}.jsonl"));
            if file.is_file() {
                return Ok(file);
            }
        }
        anyhow::bail!("Claude did not persist the requested transcript")
    }
}

impl Drop for ClaudeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn event(data: Value) -> String {
    format!(
        "event: {}\ndata: {data}\n\n",
        data["type"].as_str().unwrap()
    )
}

fn text(message: &Value) -> Option<&str> {
    message["content"]
        .as_str()
        .or_else(|| message["content"][0]["text"].as_str())
}

async fn messages(
    State(state): State<Backend>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if headers.get("x-api-key").and_then(|h| h.to_str().ok()) != Some("fixture")
        || body["stream"] != true
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some(history) = body["messages"].as_array() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let history: Vec<_> = history
        .iter()
        .filter(|m| m["role"] == "assistant" || m["role"] == "user")
        .collect();
    let Some(prompt) = history.last().copied().and_then(text) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let seq = {
        let mut log = state.prompts.lock().unwrap();
        log.push(prompt.into());
        log.len()
    };
    if prompt == "second"
        && (history.len() != 3
            || history[1]["role"] != "assistant"
            || text(history[1]) != Some("привет"))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let reply = if prompt == "second" {
        "again"
    } else {
        "привет"
    };
    let split = reply.char_indices().nth(2).unwrap().0;
    let delta = |s: &str| {
        event(
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":s}}),
        )
    };
    let start = event(json!({"type":"message_start","message":{
        "id":format!("msg_local_{seq}"),"type":"message","role":"assistant","model":body["model"],
        "content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":10,"output_tokens":0}
    }})) + &event(
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
    ) + &delta(&reply[..split]);
    let end = delta(&reply[split..])
        + &event(json!({"type":"content_block_stop","index":0}))
        + &event(
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":3}}),
        )
        + &event(json!({"type":"message_stop"}));
    let first = stream::once(async move { Ok::<_, Infallible>(start) });
    let response=match prompt {
        "stall"=>Body::from_stream(first.chain(stream::pending())),
        "survive"=>Body::from_stream(first.chain(stream::once(async move{state.release.notified().await;Ok(end)}))),
        "truncated"=>Body::from_stream(first),
        "failed"=>Body::from_stream(first.chain(stream::iter([Ok(event(json!({"type":"error","error":{"type":"invalid_request_error","message":"private failure detail"}})))]))),
        "malformed"=>Body::from_stream(first.chain(stream::iter([Ok("event: content_block_delta\ndata: {bad json}\n\n".to_owned())]))),
        _=>Body::from_stream(first.chain(stream::iter([Ok(end)])))
    };
    ([("content-type", "text/event-stream")], response).into_response()
}

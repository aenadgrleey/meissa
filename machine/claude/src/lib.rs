//! Text-only Claude Code transport. The CLI owns the transcript, and the
//! adapter reconstructs replayable records from a saved text transcript.
mod transcript;
pub use transcript::{resume, resume_with_binary};
fn binary() -> std::ffi::OsString {
    std::env::var_os("CLAUDE_CODE_EXECUTABLE").unwrap_or_else(|| "claude".into())
}
use agent_session::{
    AgentSession, Cursor, Event, EventLog, EventStream, Message, SessionId, async_trait,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    ffi::{OsStr, OsString},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::watch,
};
use uuid::Uuid;

pub async fn connect() -> Result<Box<dyn AgentSession>> {
    Ok(connect_with_binary(binary()))
}

pub fn connect_with_binary(binary: OsString) -> Box<dyn AgentSession> {
    Box::new(Claude {
        binary,
        log: EventLog::new(Uuid::new_v4().to_string()),
        state: Default::default(),
    })
}

struct Claude {
    binary: OsString,
    log: EventLog,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    resume: bool,
    pending: bool,
    // Claude only echoes the first ID of a joined prompt.
    joined_ids: std::collections::HashSet<Uuid>,
    active: Option<watch::Sender<()>>,
}

#[async_trait]
impl AgentSession for Claude {
    fn id(&self) -> SessionId {
        self.log.id()
    }

    fn subscribe(&self, after: Option<Cursor>) -> Result<EventStream> {
        self.log.subscribe(after)
    }

    async fn send(&self, messages: Vec<Message>) -> Result<()> {
        let (stop, mut cancel) = watch::channel(());
        let binary = self.binary.clone();
        let state = self.state.clone();
        let log = self.log.clone();
        let resume = {
            let mut s = state.lock().unwrap();
            ensure!(s.active.is_none(), "Claude is busy");
            ensure!(
                !s.pending,
                "Claude input has no confirmed reply. Reconcile the transcript before sending"
            );
            log.validate_batch(&messages)?;
            ensure!(
                messages.iter().all(|m| !s.joined_ids.contains(&m.id)),
                "Duplicate batch member"
            );
            s.joined_ids.extend(messages.iter().skip(1).map(|m| m.id));
            s.pending = true;
            s.active = Some(stop);
            // Never silently start a second transcript after an interrupted turn.
            std::mem::replace(&mut s.resume, true)
        };
        let input_id = messages[0].id;
        let prompt = messages
            .into_iter()
            .map(|m| m.text)
            .collect::<Vec<_>>()
            .join("\n\n");
        log.push(Event::Started);
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = cancel.changed() => Event::Cancelled,
                _ = tokio::time::sleep(Duration::from_secs(180)) => Event::Failed("Claude timed out".into()),
                output = request(&binary, &log, resume, input_id, &prompt) => match output {
                    Ok((id,answer)) => {
                        log.answer(id,answer);
                        Event::Finished
                    },
                    Err(e) => Event::Failed(e.to_string()),
                },
            };
            let mut s = state.lock().unwrap();
            s.pending = result != Event::Finished;
            s.active = None;
            log.push(result);
        });
        Ok(())
    }

    async fn cancel(&self) -> Result<()> {
        let s = self.state.lock().unwrap();
        if let Some(stop) = &s.active {
            // Leave the slot occupied until the task drops its child process.
            stop.send_replace(());
        }
        Ok(())
    }
}

async fn request(
    binary: &OsStr,
    log: &EventLog,
    resume: bool,
    input_id: Uuid,
    prompt: &str,
) -> Result<(Uuid, String)> {
    let mut child = Command::new(binary)
        .args([
            "-p",
            "--safe-mode",
            "--tools",
            "",
            "--strict-mcp-config",
            "--disable-slash-commands",
            "--system-prompt",
            "Respond to the user's text. No tools are available.",
            "--input-format",
            "stream-json",
            "--replay-user-messages",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            if resume { "--resume" } else { "--session-id" },
        ])
        .arg(log.id())
        .env_remove("ANTHROPIC_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("Could not launch Claude Code")?;
    let mut input = child.stdin.take().unwrap();
    let payload = serde_json::json!({"type":"user","uuid":input_id.to_string(),"session_id":log.id(),"message":{"role":"user","content":prompt}});
    input.write_all(format!("{payload}\n").as_bytes()).await?;
    drop(input);
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut answer = None;
    let mut reply_id = None;
    while let Some(line) = lines.next_line().await? {
        let v: Value = serde_json::from_str(&line).context("Invalid Claude stream JSON")?;
        let result = parse_value(&v, log)?;
        match v["type"].as_str() {
            Some("user") => {
                ensure!(transcript::uuid(&v)? == input_id, "Mismatched Claude input");
                log.push(Event::Accepted(Message {
                    id: input_id,
                    text: prompt.into(),
                }));
            }
            Some("assistant")
                if v["message"]["content"]
                    .as_array()
                    .is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "text")) =>
            {
                reply_id = Some(transcript::uuid(&v)?);
            }
            _ => (),
        }
        if let Some(text) = result {
            ensure!(answer.is_none(), "Duplicate Claude result");
            answer = Some(text);
        }
    }
    ensure!(
        child.wait().await?.success(),
        "Claude Code exited unsuccessfully"
    );
    let text = answer.context("Claude stream ended before result")?;
    ensure!(
        log.contains(input_id),
        "Missing Claude input acknowledgment"
    );
    Ok((reply_id.context("Missing Claude reply ID")?, text))
}

#[cfg(test)]
fn parse(line: &str, log: &EventLog) -> Result<Option<String>> {
    let v: Value = serde_json::from_str(line).context("Invalid Claude stream JSON")?;
    parse_value(&v, log)
}

fn parse_value(v: &Value, log: &EventLog) -> Result<Option<String>> {
    if let Some(id) = v["session_id"].as_str() {
        ensure!(id == log.id(), "Claude session mismatch");
    }
    match v["type"].as_str() {
        Some("system") if v["subtype"] == "init" => {
            ensure!(
                v["tools"].as_array().is_some_and(Vec::is_empty),
                "Unexpected Claude tools"
            );
        }
        Some("stream_event") if v["event"]["delta"]["type"] == "text_delta" => {
            let text = v["event"]["delta"]["text"]
                .as_str()
                .context("Missing Claude delta")?;
            log.push(Event::TextDelta(text.into()));
        }
        Some("result") => {
            if v["is_error"] != false || v["subtype"] != "success" {
                if v["result"].as_str().is_some_and(|s| {
                    s.contains("Failed to authenticate") || s.contains("Not logged in")
                }) {
                    bail!("Claude authentication failed. Check the selected CLI profile.")
                }
                if v["result"].as_str().is_some_and(|s| {
                    s.contains("hit your weekly limit") || s.contains("out of usage credits")
                }) {
                    bail!("Claude usage limit reached. Check the selected CLI profile.")
                }
                bail!("Claude reported a failed turn")
            }
            return Ok(Some(
                v["result"]
                    .as_str()
                    .context("Missing Claude answer")?
                    .into(),
            ));
        }
        _ => {}
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn text_only_no_duplicate_assistant() -> Result<()> {
        let log = EventLog::new("abc".into());
        let mut stream = log.subscribe(None)?;
        parse(
            r#"{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"hello"}}}"#,
            &log,
        )?;
        parse(
            r#"{"type":"assistant","message":{"content":[{"text":"hello"}]}}"#,
            &log,
        )?;
        let answer = parse(
            r#"{"type":"result","is_error":false,"subtype":"success","result":"hello"}"#,
            &log,
        )?;
        assert_eq!(answer.as_deref(), Some("hello"));
        drop(log);
        assert_eq!(
            stream.recv().await.unwrap().event,
            Event::TextDelta("hello".into())
        );
        assert!(stream.recv().await.is_none());
        Ok(())
    }

    #[test]
    fn usage_limit_is_reported_without_echoing_cli_output() {
        let log = EventLog::new("abc".into());
        let line = r#"{"type":"result","subtype":"success","is_error":true,"result":"You've hit your weekly limit · resets 2am · out of usage credits · sensitive"}"#;
        assert_eq!(
            parse(line, &log).unwrap_err().to_string(),
            "Claude usage limit reached. Check the selected CLI profile."
        );
    }

    #[test]
    fn rejects_bad_events() {
        let log = EventLog::new("abc".into());
        for line in [
            r#"{"type":"result","is_error":true,"subtype":"success"}"#,
            r#"{"type":"system","subtype":"init","tools":["Bash"]}"#,
            r#"{"session_id":"def"}"#,
            "bad json",
        ] {
            assert!(parse(line, &log).is_err());
        }
    }

    #[tokio::test]
    async fn busy_and_cancel_before_launch() -> Result<()> {
        let session = connect().await?;
        let mut stream = session.subscribe(None)?;
        let msg = Message::new("test");
        session.send(vec![msg.clone()]).await?;
        assert!(session.send(vec![msg]).await.is_err());
        session.cancel().await?;
        assert_eq!(stream.recv().await.unwrap().event, Event::Started);
        assert_eq!(stream.recv().await.unwrap().event, Event::Cancelled);
        session.cancel().await?;
        Ok(())
    }
}

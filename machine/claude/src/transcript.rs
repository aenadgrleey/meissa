//! Read only a caller-selected, quiescent Claude Code text session.
use super::*;
use dialog_segment::Cursor;
use std::{
    io::{BufRead, BufReader},
    path::Path,
};

pub fn resume(id: DialogSegmentId, path: &Path, after: Option<Cursor>) -> Result<OpenedSegment> {
    resume_with_binary(id, path, binary(), after)
}

pub fn resume_with_binary(
    id: DialogSegmentId,
    path: &Path,
    binary: OsString,
    after: Option<Cursor>,
) -> Result<OpenedSegment> {
    resume_configured(id, path, binary, after, None)
}

pub(super) fn resume_configured(
    id: DialogSegmentId,
    path: &Path,
    binary: OsString,
    after: Option<Cursor>,
    config: Config,
) -> Result<OpenedSegment> {
    let log = EventLog::new(id);
    let file = std::fs::File::open(path).context("Missing Claude transcript")?;
    let pending = restore(&log, BufReader::new(file))?;
    Ok(OpenedSegment {
        events: log.subscribe(after)?,
        segment: Box::new(Claude {
            prompt: String::new(),
            binary,
            config,
            log,
            state: Arc::new(Mutex::new(State {
                resume: true,
                pending,
                ..State::default()
            })),
        }),
    })
}

pub(super) fn uuid(v: &Value) -> Result<Uuid> {
    Uuid::parse_str(v["uuid"].as_str().context("Missing Claude message ID")?)
        .context("Invalid Claude message ID")
}

fn restore(log: &EventLog, transcript: impl BufRead) -> Result<bool> {
    let mut pending = false;
    let mut found = false;
    for line in transcript.lines() {
        let v: Value = serde_json::from_str(&line?).context("Incomplete Claude transcript")?;
        if v["isSidechain"] == true {
            continue;
        }
        match v["type"].as_str() {
            Some("user" | "assistant") => {
                ensure!(v["sessionId"] == log.id(), "Wrong Claude transcript")
            }
            Some("system") if v["subtype"] == "compact_boundary" => {
                bail!("Compacted transcript requires reconciliation")
            }
            _ => continue,
        }
        let id = uuid(&v)?;
        if log.contains(id) {
            continue;
        }
        let msg = &v["message"];
        if v["type"] == "user" {
            ensure!(!pending, "Unresolved Claude input");
            let text = msg["content"]
                .as_str()
                .context("Expected a text-only Claude input")?;
            log.push(Event::Accepted(Message {
                id,
                text: text.into(),
            }));
            pending = true;
            found = true;
        } else {
            ensure!(pending, "Unexpected Claude reply");
            // Claude writes a synthetic assistant message on an API failure.
            // Keep the input pending until a real answer is present.
            if v["isApiErrorMessage"] == true {
                continue;
            }
            let blocks = msg["content"]
                .as_array()
                .context("Missing Claude content")?;
            let mut text = String::new();
            for block in blocks {
                match block["type"].as_str() {
                    Some("text") => {
                        text.push_str(block["text"].as_str().context("Missing reply text")?)
                    }
                    Some("thinking" | "redacted_thinking") => (),
                    _ => bail!("Unsupported Claude transcript content"),
                }
            }
            if text.is_empty() {
                continue;
            }
            ensure!(msg["stop_reason"] == "end_turn", "Incomplete Claude reply");
            log.answer(id, text);
            pending = false;
        }
    }
    ensure!(found, "No matching Claude messages");
    Ok(pending)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pair(session: &str) -> (String, String) {
        let user = json!({"type":"user","sessionId":session,"uuid":Uuid::new_v4().to_string(),"message":{"content":"question"}});
        let reply = json!({"type":"assistant","sessionId":session,"uuid":Uuid::new_v4().to_string(),"message":{"stop_reason":"end_turn","content":[{"type":"text","text":"answer"}]}});
        (user.to_string(), reply.to_string())
    }

    #[tokio::test]
    async fn restart_recovers_only_missing_records() -> Result<()> {
        let (u, a) = pair("s");
        let (v, b) = pair("s");
        let first = EventLog::new("s".into());
        let input_id = uuid(&serde_json::from_str(&u)?)?;
        let answer_id = uuid(&serde_json::from_str(&a)?)?;
        first.push(Event::Accepted(Message {
            id: input_id,
            text: "question".into(),
        }));
        first.answer(answer_id, "answer".into());
        let mut sub = first.subscribe(None)?;
        sub.recv().await.unwrap();
        let checkpoint = sub.recv().await.unwrap().cursor.unwrap();
        drop(first);
        let next = EventLog::new("s".into());
        let transcript = format!("{u}\n{a}\n{v}\n{b}\n{b}\n");
        assert!(!restore(&next, transcript.as_bytes())?);
        let mut backfill =
            next.subscribe(Some(Cursor::from_saved(checkpoint.as_str().to_owned())))?;
        assert!(matches!(backfill.try_recv()?.event, Event::Accepted(_)));
        assert_eq!(backfill.try_recv()?.event, Event::Answer("answer".into()));
        assert!(backfill.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn api_error_does_not_complete_an_input() -> Result<()> {
        let (user, reply) = pair("s");
        let mut error: Value = serde_json::from_str(&reply)?;
        error["isApiErrorMessage"] = json!(true);
        let log = EventLog::new("s".into());
        assert!(restore(&log, format!("{user}\n{error}").as_bytes())?);
        assert_eq!(log.subscribe(None)?.len(), 1);
        Ok(())
    }

    #[test]
    fn detects_uncertain_outcome_or_wrong_transcript() {
        let (user, _) = pair("s");
        assert!(restore(&EventLog::new("s".into()), user.as_bytes()).unwrap());
        assert!(restore(&EventLog::new("other".into()), user.as_bytes()).is_err());
        assert!(restore(&EventLog::new("s".into()), b"{".as_slice()).is_err());
    }
}

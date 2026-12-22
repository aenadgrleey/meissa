//! JSON Lines on stdin/stdout. Requests share one socket and an ordered event feed.
use anyhow::{Context, Result, bail, ensure};
use dialog_orchestrator::{Envelope, Event};
use meissa_core::{ExecPrompt, MeissaClient, Reply, Request, Turn, Update};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{self, BufRead, Write},
};
use tokio::sync::mpsc;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecOptions {
    cwd: std::path::PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    call_id: Uuid,
    approve: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    exec: Option<ExecOptions>,
    id: Option<String>,
    agent: Option<String>,
    dialog: Option<Uuid>,
    text: Option<String>,
    #[serde(default)]
    history: Vec<Turn>,
    #[serde(default)]
    cancel: bool,
}

struct Pending {
    dialog: Uuid,
    message: Uuid,
    submitted: bool,
    start: Option<Uuid>,
}

fn emit(line: Value) -> Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{line}")?;
    out.flush()?;
    Ok(())
}

async fn submit(
    client: &mut MeissaClient,
    pending: &mut HashMap<String, Pending>,
    id: &str,
    input: Input,
    once: bool,
) -> Result<()> {
    if let Some(exec) = &input.exec {
        ensure!(once && !input.cancel, "Exec is only available in --oneshot");
        ensure!(
            exec.cwd.is_absolute() && exec.cwd.is_dir(),
            "Expected an absolute working directory"
        );
    }
    ensure!(
        input.id.as_ref().is_none_or(|id| !id.trim().is_empty()),
        "Empty request ID"
    );
    if input.cancel {
        ensure!(
            input.text.is_none()
                && input.agent.is_none()
                && input.dialog.is_none()
                && input.history.is_empty(),
            "Cancel takes only id and cancel"
        );
        let job = pending.get(id).context("No such pending request")?;
        let start = job.start.context("Request has not started")?;
        client
            .request(Request::CancelAnswer(job.dialog, start))
            .await?;
        return emit(json!({"id":id,"type":"cancelling","dialog":job.dialog}));
    }
    ensure!(!pending.contains_key(id), "Request ID already in flight");
    let text = input
        .text
        .filter(|t| !t.trim().is_empty())
        .context("Expected nonempty text")?;
    let dialog = match (input.agent, input.dialog) {
        (Some(agent), None) => {
            let op = if input.history.is_empty() {
                Request::NewDialog(agent)
            } else {
                Request::WithHistory(agent, input.history)
            };
            let Reply::Selected(dialog) = client.request(op).await? else {
                bail!("Missing dialog")
            };
            dialog
        }
        (None, Some(dialog)) => {
            ensure!(
                input.history.is_empty(),
                "History is only valid for a new dialog"
            );
            dialog
        }
        _ => bail!("Specify either agent or dialog"),
    };
    let op = match input.exec {
        Some(exec) => Request::SendExec(dialog, text, exec.cwd),
        None => Request::Send(dialog, text),
    };
    let Reply::Queued(message) = client.request(op).await? else {
        bail!("Missing message receipt")
    };
    pending.insert(
        id.into(),
        Pending {
            dialog,
            message,
            submitted: false,
            start: None,
        },
    );
    emit(json!({"id":id,"type":"queued","dialog":dialog,"message":message}))
}

fn observe(pending: &mut HashMap<String, Pending>, envelope: Envelope) -> Result<bool> {
    let mut finished = Vec::new();
    let mut failed = false;
    for (id, job) in pending
        .iter_mut()
        .filter(|(_, p)| p.dialog == envelope.dialog)
    {
        let matches_start = job.start.is_some() && job.start == envelope.caused_by;
        let mut done = false;
        let mut output = match &envelope.event {
            Event::Message(message, _) if *message == job.message => {
                job.submitted = true;
                continue;
            }
            Event::AnswerStarted { messages, .. } if messages.contains(&job.message) => {
                job.start = Some(envelope.id);
                json!({"type":"started"})
            }
            Event::AnswerDelta { text } if matches_start => json!({"type":"delta","text":text}),
            Event::Answer { text } if matches_start => {
                done = true;
                json!({"type":"answer","text":text})
            }
            Event::Cancelled if job.start.is_some() => {
                done = true;
                failed = true;
                json!({"type":"cancelled"})
            }
            Event::ProviderFailed {
                error, retry_at, ..
            } if job.submitted => {
                done = true;
                failed = true;
                json!({"type":"error","error":error,"retry_at":retry_at})
            }
            Event::SendStopped if job.submitted => {
                done = true;
                failed = true;
                json!({"type":"error","error":"SendStopped"})
            }
            Event::DeliveryUncertain { .. } if job.submitted => {
                done = true;
                failed = true;
                json!({"type":"error","error":"DeliveryUncertain"})
            }
            _ => continue,
        };
        output["id"] = json!(id);
        output["dialog"] = json!(job.dialog);
        emit(output)?;
        if done {
            finished.push(id.clone());
        }
    }
    for id in finished {
        pending.remove(&id);
    }
    Ok(failed)
}

async fn handle_line(
    client: &mut MeissaClient,
    pending: &mut HashMap<String, Pending>,
    line: &str,
    once: bool,
) -> Result<bool> {
    let raw = serde_json::from_str::<Value>(line);
    let id = raw
        .as_ref()
        .ok()
        .and_then(|v| v.get("id")?.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let result = match raw.and_then(serde_json::from_value::<Input>) {
        Ok(input) => submit(client, pending, &id, input, once).await,
        Err(err) => Err(err.into()),
    };
    if let Err(err) = result {
        emit(json!({"id":id,"type":"error","error":err.to_string()}))?;
        return Ok(false);
    }
    Ok(true)
}

async fn review(
    client: &mut MeissaClient,
    pending: &HashMap<String, Pending>,
    prompt: ExecPrompt,
    rx: &mut mpsc::Receiver<io::Result<String>>,
) -> Result<()> {
    let (id, job) = pending
        .iter()
        .next()
        .context("Approval without a pending request")?;
    emit(
        json!({"id":id,"type":"approval_required","dialog":job.dialog,"call_id":prompt.call_id,
        "cwd":prompt.cwd,"argv":prompt.argv}),
    )?;
    let line = tokio::time::timeout(std::time::Duration::from_secs(75), rx.recv()).await;
    let approve = match line {
        Ok(Some(Ok(text))) => serde_json::from_str::<Decision>(&text)
            .is_ok_and(|d| d.call_id == prompt.call_id && d.approve),
        _ => false,
    };
    client
        .request(Request::DecideExec(prompt.call_id, approve))
        .await?;
    emit(json!({"id":id,"type":"approval_decision","call_id":prompt.call_id,"approved":approve}))
}

pub async fn run(mut client: MeissaClient, once: bool) -> Result<()> {
    let (tx, mut rx) = mpsc::channel(32);
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            if tx.blocking_send(line).is_err() {
                break;
            }
        }
    });
    let mut pending = HashMap::new();
    let mut eof = false;
    let mut failed = false;
    while !eof || !pending.is_empty() {
        tokio::select! {
            update = client.next_update() => match update? {
                Update::Event(event) => failed |= observe(&mut pending,event)?,
                Update::Approval(prompt) => review(&mut client,&pending,prompt,&mut rx).await?,
            },
            line = rx.recv(), if !eof => {
                let Some(line) = line.transpose()? else {
                    ensure!(!once, "Expected one JSON request on stdin");
                    eof = true;
                    continue;
                };
                eof = once;
                failed |= !handle_line(&mut client, &mut pending, &line, once).await?;
            }
        }
    }
    ensure!(!once || !failed, "Request did not complete successfully");
    Ok(())
}

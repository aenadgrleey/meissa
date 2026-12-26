//! JSON Lines on stdin/stdout. Requests share one socket and an ordered event feed.
use anyhow::{Context, Result, bail, ensure};
use meissa_sdk::machine::{
    Access, Client as MachineClient, ExecPrompt, Interaction, Projection, Turn, Update,
};
use meissa_sdk::machine::{Envelope, Event};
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    id: Option<String>,
    request: Interaction,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    id: Option<String>,
    call: String,
    #[serde(default)]
    args: serde_json::Map<String, Value>,
}

async fn control(
    client: &mut MachineClient,
    pending: &HashMap<String, Pending>,
    id: &str,
    raw: Value,
    once: bool,
) -> Result<()> {
    let input: Control = if raw.get("call").is_some() {
        let call: Call = serde_json::from_value(raw)?;
        Control {
            id: call.id,
            request: Interaction::from_call(&call.call, call.args)?,
        }
    } else {
        serde_json::from_value(raw)?
    };
    ensure!(
        input.id.as_ref().is_none_or(|s| !s.trim().is_empty()),
        "Empty request ID"
    );
    ensure!(!pending.contains_key(id), "Request ID already in flight");
    match input.request.access() {
        Access::ExecApproval => {
            bail!("Use the one-shot exec approval flow")
        }
        Access::Rows => bail!("JSON Lines clients receive events, not rows"),
        Access::Streaming if once => bail!("Watching requires --keep-alive"),
        Access::Control | Access::Streaming => {}
    }
    let reply = client.dispatch(input.request).await?;
    emit(json!({"type":"result","id":id,"reply":reply}))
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
    client: &mut MachineClient,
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
        client.dialogs().cancel_answer(job.dialog, start).await?;
        return emit(json!({"id":id,"type":"cancelling","dialog":job.dialog}));
    }
    ensure!(!pending.contains_key(id), "Request ID already in flight");
    let text = input
        .text
        .filter(|t| !t.trim().is_empty())
        .context("Expected nonempty text")?;
    let dialog = match (input.agent, input.dialog) {
        (Some(agent), None) => {
            if input.history.is_empty() {
                client.dialogs().create(agent).await?
            } else {
                client.dialogs().with_history(agent, input.history).await?
            }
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
    let message = match input.exec {
        Some(exec) => client.dialogs().send_exec(dialog, text, exec.cwd).await?,
        None => client.dialogs().send(dialog, text).await?,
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
    client: &mut MachineClient,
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
    let result = match raw {
        Ok(value) if value.get("request").is_some() || value.get("call").is_some() => {
            control(client, pending, &id, value, once).await
        }
        other => match other.and_then(serde_json::from_value::<Input>) {
            Ok(input) => submit(client, pending, &id, input, once).await,
            Err(err) => Err(err.into()),
        },
    };
    if let Err(err) = result {
        emit(json!({"id":id,"type":"error","error":err.to_string()}))?;
        return Ok(false);
    }
    Ok(true)
}

async fn review(
    client: &mut MachineClient,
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
        .dialogs()
        .decide_exec(prompt.call_id, approve)
        .await?;
    emit(json!({"id":id,"type":"approval_decision","call_id":prompt.call_id,"approved":approve}))
}

pub async fn run(mut client: MachineClient, once: bool) -> Result<()> {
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
                Update::Directory(list) => emit(json!({"type":"directory","directory":list}))?,
                Update::Rows(_) | Update::Views(_) | Update::Draft(_) => bail!("Unexpected rows"),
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

pub async fn projection(mut client: MachineClient, view: Projection, watch: bool) -> Result<()> {
    if !watch {
        return emit(view.get(&mut client).await?);
    }
    let mut values = view.watch(&client.observe().await?);
    loop {
        tokio::select! {
            value = values.next() => emit(value?.clone())?,
            signal = tokio::signal::ctrl_c() => return Ok(signal?),
        }
    }
}

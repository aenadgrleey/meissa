//! A program waits for a person, leaves its process and continues in another.
mod common;
use anyhow::{Context, Result};
use common::Spike;
use remote_control_spike::{
    Code,
    exec::{CallState, Decision, Exec, Saved, Status},
    sdk::Meissa,
};
use serde_json::{Value, json};

const APPROVAL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/approval.ts");

fn states(report: &Value) -> Vec<&str> {
    let calls = report["calls"].as_array().unwrap();
    calls
        .iter()
        .map(|call| call["state"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn another_process_continues_after_the_decision() -> Result<()> {
    let spike = Spike::start().await?;
    let mut phone = spike.window("phone").await?;
    let mut laptop = spike.window("laptop").await?;
    phone.enter("before", "rev 1").await?;
    let paused = spike.cli(&["exec", "phone", APPROVAL]).await??;
    assert_eq!(paused["status"], "paused");
    assert_eq!(paused["request"], "Replace \"before\"?");
    assert_eq!(states(&paused), ["done", "waiting"]);
    assert_eq!(spike.draft("phone").await?["text"], "before");

    // The first process is gone. The user has moved to another window.
    laptop.enter("elsewhere", "rev 1").await?;
    let file = paused["file"].as_str().context("No saved program")?;
    let done = spike.cli(&["resume", file, "approve"]).await??;
    assert_eq!(done["value"], "replaced");
    assert_eq!(spike.draft("phone").await?["text"], "Approved text");
    // The draft was read once, before the pause.
    assert_eq!(states(&done), ["done", "done", "done"]);
    assert_eq!(spike.draft("laptop").await?["text"], "elsewhere");
    assert!(!std::path::Path::new(file).exists());
    Ok(())
}

async fn pause(meissa: &Meissa, source: &str) -> Result<(String, Saved)> {
    let report = Exec::new(meissa, "phone").await?.run(source, 5000).await?;
    let Status::Paused { approval, .. } = &report.status else {
        anyhow::bail!("Expected a pause: {report:?}");
    };
    // Through bytes, as a database would keep it.
    let bytes = serde_json::to_vec(&report.saved.context("Nothing saved")?)?;
    Ok((approval.clone(), serde_json::from_slice(&bytes)?))
}

#[tokio::test]
async fn a_denial_changes_nothing_and_a_wrong_approval_is_refused() -> Result<()> {
    let spike = Spike::start().await?;
    let _phone = spike.window("phone").await?;
    let meissa = Meissa::connect(&spike.socket()).await?;
    let (id, saved) = pause(&meissa, include_str!("../examples/approval.ts")).await?;
    let wrong = Exec::resume(&meissa, saved.clone(), "other", Decision::Approved).await;
    assert!(wrong.is_err());
    let no = Decision::Denied {
        reason: "no".into(),
    };
    let report = Exec::resume(&meissa, saved, &id, no).await?;
    assert_eq!(report.status, Status::Completed { value: json!("no") });
    assert_eq!(spike.draft("phone").await?["rev"], 0);
    Ok(())
}

#[tokio::test]
async fn the_world_can_change_during_the_pause() -> Result<()> {
    let spike = Spike::start().await?;
    let mut phone = spike.window("phone").await?;
    let meissa = Meissa::connect(&spike.socket()).await?;
    let approval = include_str!("../examples/approval.ts");

    // A stale draft is still refused after the approval.
    let (id, saved) = pause(&meissa, approval).await?;
    phone.enter("typed while waiting", "rev 1").await?;
    let report = Exec::resume(&meissa, saved, &id, Decision::Approved).await?;
    let last = report.calls.last().context("No calls")?;
    assert_eq!(last.state, CallState::Refused { code: Code::Stale });

    // A new MCP server and a missing panel do not stop the program from continuing.
    let toggle = "await machine.approvals.request({ summary: 'x' });
        await remote.toggleKeyboard();";
    let (id, saved) = pause(&meissa, toggle).await?;
    spike.cli(&["mcp", "calendar", "on"]).await??;
    phone
        .enter("/off toggleKeyboard", "| state, setDraft")
        .await?;
    let report = Exec::resume(&meissa, saved, &id, Decision::Approved).await?;
    let last = report.calls.last().context("No calls")?;
    assert_eq!(
        last.state,
        CallState::Refused {
            code: Code::UnknownAction
        }
    );

    // A reopened window has a new ID, so an approved program cannot reach it.
    let (id, saved) = pause(&meissa, approval).await?;
    phone.kill().await?;
    let mut again = loop {
        match spike.window("phone").await {
            Ok(window) => break window,
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
        }
    };
    let report = Exec::resume(&meissa, saved, &id, Decision::Approved).await?;
    let last = report.calls.last().context("No calls")?;
    assert_eq!(
        last.state,
        CallState::Refused {
            code: Code::UnknownTarget
        }
    );
    again.enter("mine", "rev 1").await?;
    Ok(())
}

#[tokio::test]
async fn a_program_can_pause_twice_and_waits_for_a_running_call() -> Result<()> {
    let spike = Spike::start().await?;
    let mut phone = spike.window("phone").await?;
    let meissa = Meissa::connect(&spike.socket()).await?;
    let twice = "const first = await machine.approvals.request({ summary: 'one' });
        const second = await machine.approvals.request({ summary: 'two' });
        return [first.state, second.state];";
    let (one, saved) = pause(&meissa, twice).await?;
    let report = Exec::resume(&meissa, saved, &one, Decision::Approved).await?;
    let Status::Paused {
        approval: two,
        request,
    } = report.status
    else {
        anyhow::bail!("Expected a second pause");
    };
    assert_eq!(request, "two");
    assert_ne!(one, two);
    let saved = report.saved.context("Nothing saved")?;
    let report = Exec::resume(&meissa, saved, &two, Decision::Approved).await?;
    assert_eq!(
        report.status,
        Status::Completed {
            value: json!(["approved", "approved"])
        }
    );

    // A window call has no known outcome yet, so saving has to wait for it.
    phone.enter("/hold", "holding").await?;
    let both = "const [answer, { draft }] = await Promise.all([
            machine.approvals.request({ summary: 'both' }), remote.state()]);
        return [answer.state, draft.rev];";
    let release = async {
        phone.wait_for("holding state").await?;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        phone.enter("/release", "ran state").await
    };
    let (paused, released) = tokio::join!(pause(&meissa, both), release);
    released?;
    let (id, saved) = paused?;
    let report = Exec::resume(&meissa, saved, &id, Decision::Approved).await?;
    assert_eq!(
        report.status,
        Status::Completed {
            value: json!(["approved", 0])
        }
    );
    Ok(())
}

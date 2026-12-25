//! Programs run against real window processes and the real type checker.
mod common;
use anyhow::Result;
use common::{Process, Spike};
use remote_control_spike::{
    Code,
    exec::{CallState, Exec, Report, Status},
    sdk::Meissa,
};
use serde_json::{Value, json};

const TRANSLATE: &str = include_str!("../examples/translate.ts");

async fn open() -> Result<(Spike, Process, Process, Meissa)> {
    let spike = Spike::start().await?;
    let phone = spike.window("phone").await?;
    let laptop = spike.window("laptop").await?;
    let meissa = Meissa::connect(&spike.socket()).await?;
    Ok((spike, phone, laptop, meissa))
}

fn value(report: Report) -> Value {
    match report.status {
        Status::Completed { value } => value,
        other => panic!("{other:?}"),
    }
}

fn states(report: &Report) -> Vec<(&str, CallState)> {
    report
        .calls
        .iter()
        .map(|call| (call.action.as_str(), call.state.clone()))
        .collect()
}

async fn problems(exec: &Exec, source: &str) -> Result<String> {
    let report = exec.run(source, 1000).await?;
    assert!(
        report.calls.is_empty(),
        "A rejected program called {:?}",
        report.calls
    );
    let Status::Rejected { problems } = report.status else {
        panic!("{source} was accepted: {:?}", report.status);
    };
    Ok(problems
        .iter()
        .map(|p| format!("{}: {}\n", p.line, p.message))
        .collect())
}

#[tokio::test]
async fn the_program_controls_its_origin_while_another_window_is_active() -> Result<()> {
    let (spike, mut phone, mut laptop, meissa) = open().await?;
    phone.enter("Привет", "rev 1").await?;
    laptop.enter("Привет", "rev 1").await?;
    let report = Exec::new(&meissa, "phone")
        .await?
        .run(TRANSLATE, 5000)
        .await?;
    let names: Vec<_> = report.calls.iter().map(|c| c.action.as_str()).collect();
    assert_eq!(
        names,
        ["remote.state", "machine.translator.run", "remote.setDraft"]
    );
    assert_eq!(value(report), "Hello");
    assert_eq!(spike.draft("phone").await?["text"], "Hello");
    assert_eq!(spike.draft("laptop").await?["text"], "Привет");
    Ok(())
}

#[tokio::test]
async fn type_errors_stop_a_program_before_its_first_action() -> Result<()> {
    let (_spike, _phone, _laptop, meissa) = open().await?;
    let exec = Exec::new(&meissa, "phone").await?;
    let write = "await remote.setDraft({ text: \"no\", rev: 0 });\n";
    for (source, expected) in [
        (
            "await remote.toggleSidebar();",
            "2: TS2339: Property 'toggleSidebar'",
        ),
        (
            "await remote.setDraft({ text: 'x' });",
            "2: TS2741: Property 'rev'",
        ),
        (
            "const { draft } = await remote.state(); const n: number = draft.text;",
            "2: TS2322",
        ),
        (
            "return (await machine.translator.run({ text: 'x' })).text;",
            "2: TS2339",
        ),
        (
            "const n: number = JSON.parse('1');",
            "2: TS2322: Type 'unknown'",
        ),
        (
            "await fetch('https://example.com');",
            "2: TS2304: Cannot find name 'fetch'",
        ),
        ("const x: any = 1;", "2: 'any'"),
        ("const x = 1 as unknown as string;", "2: 'as'"),
        ("const x = [1][0]!;", "2: '!'"),
        (
            "function f(x: unknown): x is string { return true; }",
            "2: A type predicate",
        ),
        (
            "// @ts-ignore\nawait remote.nope();",
            "2: Fix the type error",
        ),
        ("remote.state();", "2: Await this action"),
        ("remotes['laptop'].state();", "2: Await this action"),
    ] {
        let found = problems(&exec, &format!("{write}{source}")).await?;
        assert!(found.contains(expected), "{source}\n{found}");
    }
    Ok(())
}

#[tokio::test]
async fn files_network_and_shell_are_absent_even_without_the_type_check() -> Result<()> {
    let (_spike, _phone, _laptop, meissa) = open().await?;
    let exec = Exec::new(&meissa, "phone").await?;
    let source = "return [typeof fetch, typeof process, typeof Deno, typeof Bun,
        typeof WebSocket, typeof setTimeout]";
    let report = exec.run_unchecked(source, 1000).await;
    assert_eq!(value(report), json!(vec!["undefined"; 6]));
    for source in [
        "import fs from 'node:fs'; return 1",
        "return await import('node:fs')",
        "return require('node:fs')",
        "return require('child_process')",
    ] {
        let report = exec.run_unchecked(source, 1000).await;
        assert!(
            matches!(report.status, Status::Failed { .. }),
            "{source}: {report:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_program_recovers_when_the_draft_changes_under_it() -> Result<()> {
    let (spike, mut phone, mut laptop, meissa) = open().await?;
    phone.enter("Привет", "rev 1").await?;
    laptop.enter("/hold", "holding").await?;
    let exec = Exec::new(&meissa, "phone").await?;
    // The first attempt waits on the laptop between reading and writing the draft.
    let slow = TRANSLATE.replace(
        "const translation",
        "if (attempt === 0) await remotes.laptop.state();\n  const translation",
    );
    let user = async {
        laptop.wait_for("holding state").await?;
        phone.enter("Буду в семь", "rev 2").await?;
        laptop.enter("/release", "ran state").await
    };
    let (report, user) = tokio::join!(exec.run(&slow, 10_000), user);
    user?;
    let report = report?;
    assert!(
        states(&report).contains(&("remote.setDraft", CallState::Refused { code: Code::Stale }))
    );
    assert_eq!(value(report), "I'll be there at seven");
    assert_eq!(spike.draft("phone").await?["rev"], 3);
    Ok(())
}

#[tokio::test]
async fn an_endless_loop_stops_and_reports_what_already_ran() -> Result<()> {
    let (spike, _phone, _laptop, meissa) = open().await?;
    let exec = Exec::new(&meissa, "phone").await?;
    let source = "await remote.setDraft({ text: 'half', rev: 0 }); while (true) {}";
    let started = std::time::Instant::now();
    let report = exec.run(source, 300).await?;
    assert!(started.elapsed().as_secs() < 5);
    assert_eq!(states(&report), [("remote.setDraft", CallState::Done)]);
    assert!(matches!(&report.status, Status::Failed { kind, .. } if kind == "TimeoutExceeded"));
    assert_eq!(spike.draft("phone").await?["text"], "half");
    Ok(())
}

#[tokio::test]
async fn a_partial_failure_separates_done_refused_and_unknown_calls() -> Result<()> {
    let (_spike, mut phone, _laptop, meissa) = open().await?;
    let exec = Exec::new(&meissa, "phone").await?;
    let source = "await remotes.laptop.setDraft({ text: 'kept', rev: 0 });
        try { await remotes.laptop.setDraft({ text: 'old', rev: 0 }); } catch {}
        await remote.toggleKeyboard();";
    phone.enter("/hold", "holding").await?;
    let close = async {
        phone.wait_for("holding toggleKeyboard").await?;
        phone.kill().await
    };
    let (report, closed) = tokio::join!(exec.run(source, 10_000), close);
    closed?;
    let report = report?;
    assert_eq!(
        states(&report),
        [
            ("remotes.laptop.setDraft", CallState::Done),
            (
                "remotes.laptop.setDraft",
                CallState::Refused { code: Code::Stale }
            ),
            ("remote.toggleKeyboard", CallState::Unknown),
        ]
    );
    assert!(matches!(report.status, Status::Failed { .. }));
    Ok(())
}

#[tokio::test]
async fn the_api_follows_windows_panels_and_mcp_servers() -> Result<()> {
    let (spike, _phone, mut laptop, meissa) = open().await?;
    let before = Exec::new(&meissa, "phone").await?.declarations()?;
    assert!(before.contains("laptop: {") && before.contains("toggleSidebar: "));
    assert!(!before.contains("declare const mcp"));

    let stale = Exec::new(&meissa, "phone").await?;
    laptop
        .enter("/off toggleSidebar", "| state, setDraft")
        .await?;
    for server in ["calendar", "odd"] {
        spike.cli(&["mcp", server, "on"]).await??;
    }
    let exec = Exec::new(&meissa, "phone").await?;
    let after = exec.declarations()?;
    assert!(!after.contains("toggleSidebar: ") && after.contains("\"create-event\""));
    assert!(after.contains("repeat?: \"daily\" | \"weekly\""), "{after}");
    // One tool with an unknown schema is left out. Its neighbor stays.
    assert_eq!(exec.skipped.len(), 1);
    assert!(exec.skipped[0].contains("strange") && after.contains("ping: "));

    let event = "await mcp.calendar['create-event']({ title: 'Tea', start: '2026-12-23T19:00Z' });
        return 'created'";
    assert_eq!(value(exec.run(event, 1000).await?), "created");
    let bad = event.replace("start:", "begin:");
    assert!(problems(&exec, &bad).await?.contains("begin"));

    // Checked against the old API, then refused by the window itself.
    let report = stale
        .run("await remotes.laptop.toggleSidebar();", 1000)
        .await?;
    let refused = CallState::Refused {
        code: Code::UnknownAction,
    };
    assert_eq!(states(&report), [("remotes.laptop.toggleSidebar", refused)]);
    Ok(())
}

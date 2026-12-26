use anyhow::{Context, Result, ensure};
use provider_tests::ClaudeServer;
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    time::timeout,
};

const WAIT: Duration = Duration::from_secs(30);

fn command(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_meissa"));
    cmd.env("HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

async fn start(home: &Path) -> Result<Child> {
    start_machine(command(home)).await
}

async fn start_machine(mut cmd: Command) -> Result<Child> {
    let mut host = cmd
        .args(["machine", "serve"])
        .stdin(Stdio::null())
        .spawn()?;
    let mut output = BufReader::new(host.stderr.take().unwrap()).lines();
    let line = timeout(WAIT, output.next_line())
        .await??
        .context("No Machine greeting")?;
    ensure!(line.starts_with("Machine listening"), "{line}");
    Ok(host)
}
async fn stop(mut host: Child) -> Result<()> {
    use rustix::process::{Pid, Signal, kill_process};
    kill_process(
        Pid::from_raw(host.id().unwrap() as i32).unwrap(),
        Signal::TERM,
    )?;
    ensure!(
        timeout(WAIT, host.wait()).await??.success(),
        "Machine failed to drain"
    );
    Ok(())
}
async fn run(home: &Path, mode: &str, input: &str) -> Result<String> {
    let mut child = command(home).arg(mode).spawn()?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .await?;
    let out = timeout(WAIT, child.wait_with_output()).await??;
    ensure!(
        out.status.success() && out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}
async fn until(child: &mut Child, end: &str) -> Result<String> {
    let mut bytes = Vec::new();
    let read = async {
        while !bytes.ends_with(end.as_bytes()) {
            bytes.push(child.stdout.as_mut().unwrap().read_u8().await?);
        }
        Ok::<_, std::io::Error>(())
    };
    let result = timeout(WAIT, read).await;
    let text = String::from_utf8(bytes)?;
    match result {
        Ok(Ok(())) => Ok(text),
        other => anyhow::bail!("Waited for {end:?}, {other:?}. Got {text:?}"),
    }
}
async fn setup(server: &ClaudeServer) -> Result<()> {
    let out = run(
        server.path(),
        "--tui",
        &format!(
            "/provider local claude {} {}/profile\n/agent one local\n/agent two local Be brief\n",
            Path::new(&server.launcher()).display(),
            server.path().display()
        ),
    )
    .await?;
    ensure!(out.contains("Agent two added"), "{out}");
    Ok(())
}
fn lines(text: &str) -> Vec<Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}
fn receipt(text: &str) -> &str {
    text.lines()
        .find_map(|s| s.strip_prefix("Dialog "))
        .unwrap()
}

#[tokio::test]
async fn mode_selection_and_host_ownership() -> Result<()> {
    let home = tempfile::tempdir()?;
    let modes = ["--machine", "--tui", "--oneshot", "--keep-alive"];
    for (i, mode) in modes.iter().enumerate() {
        for other in &modes[i + 1..] {
            let out = command(home.path()).args([mode, other]).output().await?;
            assert!(!out.status.success() && out.stdout.is_empty());
            assert!(String::from_utf8(out.stderr)?.contains("Expected one mode"));
        }
    }
    for mode in [None, Some("--tui"), Some("--oneshot"), Some("--keep-alive")] {
        let out = command(home.path()).args(mode).output().await?;
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(String::from_utf8(out.stderr)?.contains("Start it with: meissa machine serve"));
    }
    assert!(!home.path().join(".meissa").exists());
    let host = start(home.path()).await?;
    let duplicate = timeout(WAIT, command(home.path()).arg("--machine").output()).await??;
    assert!(
        !duplicate.status.success()
            && String::from_utf8(duplicate.stderr)?.contains("already running")
    );
    let out = command(home.path()).output().await?;
    assert!(out.status.success() && String::from_utf8(out.stdout)?.contains("No agents"));
    stop(host).await?;
    assert!(!home.path().join(".meissa/default.sock").exists());
    Ok(())
}

#[tokio::test]
async fn two_terminals_disconnect_independently() -> Result<()> {
    let server = ClaudeServer::start().await?;
    let home = server.path();
    let host = start(home).await?;
    setup(&server).await?;
    let mut a = command(home).spawn()?;
    let mut b = command(home).arg("--tui").spawn()?;
    a.stdin.as_mut().unwrap().write_all(b"/new one\n").await?;
    until(&mut a, "Dialog ").await?;
    let id = until(&mut a, "\n").await?;
    b.stdin
        .as_mut()
        .unwrap()
        .write_all(format!("/use {id}").as_bytes())
        .await?;
    until(&mut b, &format!("Dialog {id}")).await?;
    a.stdin.as_mut().unwrap().write_all(b"survive\n").await?;
    until(&mut a, "пр").await?;
    until(&mut b, "пр").await?;
    a.stdin.take().unwrap().write_all(b"/quit\n").await?;
    assert!(timeout(WAIT, a.wait()).await??.success());
    server.release();
    until(&mut b, "ивет\n").await?;
    drop(b.stdin.take());
    assert!(timeout(WAIT, b.wait()).await??.success());
    let out = run(home, "--tui", &format!("/use {id}/history\n")).await?;
    assert_eq!(out.matches("Answer: привет").count(), 1, "{out}");
    assert_eq!(server.prompts(), ["survive"]);
    stop(host).await
}

#[tokio::test]
async fn json_lines_restart_switch_and_replay() -> Result<()> {
    let server = ClaudeServer::start().await?;
    let home = server.path();
    let host = start(home).await?;
    setup(&server).await?;
    let out = run(
        home,
        "--oneshot",
        "{\"id\":\"a\",\"agent\":\"one\",\"text\":\"first\"}\n{}\n",
    )
    .await?;
    let first = lines(&out);
    let dialog = first[0]["dialog"].as_str().unwrap();
    assert!(first.iter().all(|e| e["id"] == "a"));
    assert_eq!(first.last().unwrap()["text"], "привет");
    stop(host).await?;
    let host = start(home).await?;
    let input = format!(
        "{}\n{}\n{}\n",
        json!({"id":"bad","agent":"one","text":"never","history":[{"user":"one","assistant":"two"}]}),
        json!({"id":"b","dialog":dialog,"text":"second"}),
        json!({"id":"c","agent":"one","text":"first"})
    );
    let output = lines(&run(home, "--keep-alive", &input).await?);
    for (id, text) in [("b", "again"), ("c", "привет")] {
        let answers: Vec<_> = output
            .iter()
            .filter(|e| e["type"] == "answer" && e["id"] == id)
            .collect();
        assert_eq!(answers.len(), 1, "{output:?}");
        assert_eq!(answers[0]["text"], text);
    }
    assert!(
        output
            .iter()
            .any(|e| e["id"] == "bad" && e["type"] == "error")
    );
    assert_eq!(server.prompts().len(), 3);
    for (agent, text) in [("two", "next"), ("one", "back")] {
        run(home, "--tui", &format!("/use {dialog}\n/switch {agent}\n")).await?;
        let out = run(
            home,
            "--oneshot",
            &json!({"dialog":dialog,"text":text}).to_string(),
        )
        .await?;
        assert_eq!(lines(&out).last().unwrap()["text"], "привет");
    }
    let requests = server.prompts();
    assert_eq!(requests.len(), 7);
    assert!(requests[3].starts_with("Summarize"));
    assert!(
        requests[4].contains("Be brief")
            && requests[4].contains("привет")
            && !requests[4].contains("second")
    );
    assert!(requests[6].contains("back") && !requests[6].contains("Be brief"));
    let history = run(home, "--tui", &format!("/use {dialog}\n/history\n")).await?;
    assert_eq!(history.matches("Answer:").count(), 4, "{history}");
    assert_eq!(requests, server.prompts());
    stop(host).await?;
    let db = rusqlite::Connection::open(home.join(".meissa/meissa.db"))?;
    let distinct:i64=db.query_row("SELECT count(DISTINCT json_extract(d.payload,'$.native')) FROM driver_checkpoints d JOIN events e ON e.seq=d.seq WHERE e.dialog=?",[dialog],|r|r.get(0))?;
    assert_eq!(distinct, 3);
    Ok(())
}

#[tokio::test]
async fn cancel_stream_by_id() -> Result<()> {
    let server = ClaudeServer::start().await?;
    let home = server.path();
    let host = start(home).await?;
    setup(&server).await?;
    let mut child = command(home).arg("--keep-alive").spawn()?;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"{\"id\":\"x\",\"agent\":\"one\",\"text\":\"stall\"}\n")
        .await?;
    until(&mut child, "\"type\":\"delta\"}\n").await?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"{\"id\":\"x\",\"cancel\":true}\n")
        .await?;
    let out = timeout(WAIT, child.wait_with_output()).await??;
    let records = lines(&String::from_utf8(out.stdout)?);
    assert_eq!(records.last().unwrap()["type"], "cancelled", "{records:?}");
    stop(host).await
}

#[tokio::test]
async fn recover_after_process_death_without_resending() -> Result<()> {
    let server = ClaudeServer::start().await?;
    let home = server.path();
    let mut host = start(home).await?;
    setup(&server).await?;
    let mut client = command(home).arg("--tui").spawn()?;
    client
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"/new one\nsurvive\n")
        .await?;
    let output = until(&mut client, "пр").await?;
    let dialog = receipt(&output);
    host.kill().await?;
    // The terminal stays open, refuses to send and comes back by itself.
    until(&mut client, "Reconnecting\n").await?;
    let input = client.stdin.as_mut().unwrap();
    input.write_all(b"while it is down\n").await?;
    server.release();
    let host = start(home).await?;
    until(&mut client, "Connected to Machine again\n").await?;
    timeout(WAIT, async {
        loop {
            let out = run(home, "--tui", &format!("/use {dialog}\n/retry\n/history\n")).await?;
            if out.contains("Answer: привет") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let out = run(home, "--tui", &format!("/use {dialog}\n/history\n")).await?;
    assert_eq!(out.matches("Answer: привет").count(), 1);
    // "пр" is on the screen already, so only the rest may follow.
    until(&mut client, "ивет\n").await?;
    client.stdin.take().unwrap().write_all(b"/quit\n").await?;
    let closed = timeout(WAIT, client.wait_with_output()).await??;
    assert!(closed.status.success());
    let errors = String::from_utf8(closed.stderr)?;
    assert!(errors.contains("Nothing was sent"), "{errors}");
    assert_eq!(server.prompts(), ["survive"]);
    stop(host).await
}

#[tokio::test]
async fn malformed_requests_are_isolated_and_keep_their_ids() -> Result<()> {
    let home = tempfile::tempdir()?;
    let host = start(home.path()).await?;
    let mut once = command(home.path()).arg("--oneshot").spawn()?;
    once.stdin
        .take()
        .unwrap()
        .write_all(b"{\"id\":\"x\",\"unknown\":true}\n")
        .await?;
    let out = timeout(WAIT, once.wait_with_output()).await??;
    assert!(!out.status.success());
    let record: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(record["id"], "x");
    assert_eq!(record["type"], "error");
    let input = format!(
        "bad json\n{}\n",
        json!({"id":"second","agent":"missing","text":"hello"})
    );
    let records = lines(&run(home.path(), "--keep-alive", &input).await?);
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|record| record["type"] == "error"));
    assert_eq!(records[1]["id"], "second");
    assert_eq!(records[1]["error"], "Unknown agent");
    stop(host).await
}

#[tokio::test]
async fn oneshot_only_approves_the_current_call() -> Result<()> {
    use meissa_core::{Connection, ExecPrompt, Frame, Reply, Request};
    use tokio::net::UnixListener;
    use uuid::Uuid;

    let home = tempfile::tempdir()?;
    let root = home.path().join(".meissa");
    std::fs::create_dir(&root)?;
    let listener = UnixListener::bind(root.join("default.sock"))?;
    for decision in ["approve", "deny", "mismatch", "invalid", "eof"] {
        let mut client = command(home.path()).arg("--oneshot").spawn()?;
        let mut input = client.stdin.take().unwrap();
        let dialog = Uuid::new_v4();
        let call_id = Uuid::new_v4();
        let request = json!({"id":"check","dialog":dialog,"text":"test","exec":{"cwd":root}});
        input.write_all(format!("{request}\n").as_bytes()).await?;
        let mut peer = Connection::new(timeout(WAIT, listener.accept()).await??.0)?;
        peer.write(&Frame::<meissa_sdk::Event>::Ready { has_agents: true })
            .await?;
        assert!(
            matches!(peer.read::<Request>().await?, Some(Request::SendExec(id,_,cwd)) if id==dialog && cwd==root)
        );
        peer.write(&Frame::<meissa_sdk::Event>::Result(Ok(Reply::Queued(
            Uuid::new_v4(),
        ))))
        .await?;
        peer.write(&Frame::<meissa_sdk::Event>::Approval(ExecPrompt {
            call_id,
            cwd: root.clone(),
            argv: vec!["/usr/bin/uuidgen".into()],
        }))
        .await?;
        let queued = until(&mut client, "\n").await?;
        assert_eq!(lines(&queued)[0]["type"], "queued");
        let prompt = until(&mut client, "\n").await?;
        assert_eq!(lines(&prompt)[0]["call_id"], call_id.to_string());
        let response = match decision {
            "mismatch" => json!({"call_id":Uuid::new_v4(),"approve":true}).to_string(),
            "invalid" => "malformed".to_string(),
            "eof" => String::new(),
            _ => json!({"call_id":call_id,"approve":decision=="approve"}).to_string(),
        };
        if !response.is_empty() {
            input.write_all(format!("{response}\n").as_bytes()).await?;
        }
        drop(input);
        assert!(matches!(timeout(WAIT,peer.read::<Request>()).await??,
            Some(Request::DecideExec(id,allow)) if id==call_id && allow==(decision=="approve")));
        drop(peer);
        timeout(WAIT, client.wait()).await??;
    }
    Ok(())
}

#[tokio::test]
async fn profile_commands_work_without_a_dialog_or_live_credentials() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let launcher = home.join("fixture");
    std::fs::write(
        &launcher,
        r#"#!/bin/sh
set -eu
test "$1" = auth && test "$2" = status || exit 1
test "$ANTHROPIC_PROFILE" = team
test "$CLAUDE_CONFIG_DIR" = "$HOME/team"
echo '{"loggedIn":true,"email":"team@example.test","subscriptionType":"test"}'
"#,
    )?;
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700))?;
    let host = start(home).await?;
    let input = format!(
        "/profile personal openai\n/profile work openai\n/profile review claude {} {}/team team\n/agent writer personal\n/set-profile writer work\n/rename-profile work business\n/refresh review\n",
        launcher.display(),
        home.display()
    );
    run(home, "--tui", &input).await?;
    stop(host).await?;
    let host = start(home).await?;
    let list = run(home, "--tui", "/list\n").await?;
    assert!(list.contains("Profile review (Claude Code) Authorized team@example.test test"));
    assert!(list.contains("Profile personal (OpenAI) Unknown"));
    assert!(list.contains("Profile business (OpenAI) Unknown"));
    assert!(list.contains("Agent writer (business)"));
    stop(host).await
}

#[tokio::test]
async fn signing_out_survives_restart_and_keeps_the_other_profile_bound() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    // Keep credentials available to both Machine processes so only the
    // persisted sign-out can prevent a global refresh from restoring access.
    let host_command = || {
        let mut cmd = command(home);
        cmd.env("MEISSA_OPENAI_API_KEY_FIRST", "synthetic-first-credential")
            .env(
                "MEISSA_OPENAI_API_KEY_SECOND",
                "synthetic-second-credential",
            );
        cmd
    };
    let host = start_machine(host_command()).await?;
    run(
        home,
        "--tui",
        concat!(
            "/profile personal api-key FIRST\n",
            "/agent writer personal\n",
            "/rename-profile personal work\n",
            "/profile personal api-key SECOND\n",
            "/refresh\n",
        ),
    )
    .await?;
    async fn verify(home: &Path, expected: &str) -> Result<()> {
        timeout(WAIT, async {
            loop {
                let list = run(home, "--tui", "/list\n").await?;
                ensure!(
                    !list.contains("synthetic-"),
                    "Credential exposed to the client"
                );
                ensure!(
                    list.contains("Agent writer (work)"),
                    "Existing binding changed"
                );
                if list.contains("Profile work (OpenAI) Authorized")
                    && list.contains(&format!("Profile personal (OpenAI) {expected}"))
                    && !list.contains(" checking")
                {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await?
    }
    verify(home, "Authorized").await?;
    run(home, "--tui", "/sign-out personal\n").await?;
    verify(home, "SignInRequired").await?;
    stop(host).await?;
    let host = start_machine(host_command()).await?;
    run(home, "--tui", "/refresh\n").await?;
    verify(home, "SignInRequired").await?;
    run(home, "--tui", "/sign-in personal\n").await?;
    verify(home, "Authorized").await?;
    stop(host).await?;
    let db = std::fs::read(home.join(".meissa/meissa.db"))?;
    assert!(
        !db.windows(b"synthetic-".len())
            .any(|part| part == b"synthetic-")
    );
    Ok(())
}

#[tokio::test]
async fn control_requests_work_in_process_and_via_a_persistent_socket() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let mut embedded = command(home)
        .args(["machine", "--local", "--keep-alive"])
        .spawn()?;
    let requests = [
        json!({"id":"reg","request":{"Register":{"Codex":{"name":"personal"}}}}),
        json!({"id":"agent","request":{"Register":{"Agent":{"name":"writer","provider":"personal","instructions":"before"}}}}),
        json!({"id":"new","request":{"CreateDialog":"writer"}}),
        json!({"id":"edit","request":{"ConfigureAgent":["writer",{"Model":"future-model"}]}}),
        json!({"id":"invalid","request":{"AnswerStarted":{}}}),
        json!({"id":"bad","request":"List","text":"not a send"}),
        json!({"id":"list","request":"List"}),
    ];
    let mut input = embedded.stdin.take().unwrap();
    for request in requests {
        input.write_all(format!("{request}\n").as_bytes()).await?;
    }
    drop(input);
    let output = timeout(WAIT, embedded.wait_with_output()).await??;
    assert!(output.status.success());
    let result = lines(&String::from_utf8(output.stdout)?);
    assert_eq!(result.len(), 7);
    assert_eq!(result[4]["type"], "error");
    assert_eq!(result[5]["type"], "error");
    let id = result[2]["reply"]["Selected"]
        .as_str()
        .context("Missing dialog")?;
    let snapshot = &result[6]["reply"]["Directory"];
    assert_eq!(
        snapshot["agent_settings"]["writer"]["model"],
        "future-model"
    );
    assert!(snapshot["segment_settings"][id]["model"].is_null());
    assert!(!home.join(".meissa/default.sock").exists());

    let host = start(home).await?;
    let listed = lines(&run(home, "--oneshot", "{\"request\":\"List\"}\n").await?);
    assert_eq!(&listed[0]["reply"]["Directory"], snapshot);
    let mut watch = command(home).arg("--keep-alive").spawn()?;
    watch
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"{\"id\":\"watch\",\"request\":{\"WatchDirectory\":true}}\n")
        .await?;
    let mut reader = BufReader::new(watch.stdout.take().unwrap()).lines();
    let ack: Value = serde_json::from_str(&timeout(WAIT, reader.next_line()).await??.unwrap())?;
    assert_eq!(ack["reply"], "Submitted");
    let commands = format!(
        "/profile work codex\n/use {id}\n/use-profile work\n/segment-model next\n/segment-instructions after\n/instructions writer later\n/list\n"
    );
    let tui = run(home, "--tui", &commands).await?;
    assert!(tui.contains("profile work model next instructions \"after\""));
    timeout(WAIT, async {
        while let Some(line) = reader.next_line().await? {
            let event: Value = serde_json::from_str(&line)?;
            ensure!(
                event["type"] == "directory",
                "unexpected subscription event"
            );
            let d = &event["directory"];
            if d["agent_settings"]["writer"]["instructions"] == "later" {
                assert_eq!(d["segment_settings"][id]["profile"], "work");
                assert_eq!(d["segment_settings"][id]["instructions"], "after");
                assert_eq!(d["agent_settings"]["writer"]["profile"], "personal");
                return Ok(());
            }
        }
        anyhow::bail!("Missing directory update")
    })
    .await??;
    drop(watch.stdin.take());
    assert!(timeout(WAIT, watch.wait()).await??.success());
    stop(host).await
}

#[tokio::test]
async fn describe_group_matches_the_full_catalog_without_a_machine() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let describe = |group: &str| {
        let mut cmd = command(temp.path());
        cmd.env_remove("HOME").args(["describe", group]);
        cmd
    };
    let catalog = meissa_sdk::describe();
    let mut groups = std::collections::BTreeMap::<_, Vec<_>>::new();
    for operation in catalog["operations"].as_array().unwrap() {
        let name = operation["method"].as_str().unwrap();
        let (group, _) = name.split_once('.').unwrap();
        groups.entry(group).or_default().push(operation);
    }
    assert!(groups.contains_key("agents") && groups.contains_key("segments"));
    for (group, operations) in &groups {
        let scoped = command(temp.path())
            .env_remove("HOME")
            .args(["machine", group, "describe"])
            .output()
            .await?;
        for output in [scoped, describe(group).output().await?] {
            assert!(output.status.success(), "{group}");
            let result: Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(result, json!({"operations": operations}), "{group}");
        }
    }
    let unknown = describe("agent").output().await?;
    assert!(!unknown.status.success());
    assert!(unknown.stdout.is_empty());
    let error = String::from_utf8(unknown.stderr)?;
    assert!(error.contains("Unknown SDK group"));
    for group in groups.keys() {
        assert!(error.contains(group));
    }
    Ok(())
}

#[tokio::test]
async fn named_sdk_calls_and_projection_streams_share_the_public_contract() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let output = command(home)
        .arg("describe")
        .env_remove("HOME")
        .output()
        .await?;
    assert!(output.status.success());
    let spec: Value = serde_json::from_slice(&output.stdout)?;
    let methods = spec["operations"].as_array().unwrap();
    for method in methods {
        assert!(
            method["description"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()),
            "Missing event documentation for {}",
            method["method"]
        );
    }
    assert!(methods.iter().all(|m| m["method"] != "agents.bind"));
    let set_profile = methods
        .iter()
        .find(|m| m["method"] == "agents.set_profile")
        .unwrap();
    assert_eq!(
        set_profile["args"]["properties"]["profile"]["type"],
        "string"
    );
    assert_eq!(set_profile["reply"], "Directory");
    assert!(spec["projections"]["agents"].is_object());
    assert!(!home.join(".meissa").exists());

    let host = start(home).await?;
    let mut child = command(home).args(["machine", "watch", "agents"]).spawn()?;
    let mut stream = BufReader::new(child.stdout.take().unwrap()).lines();
    assert_eq!(
        timeout(WAIT, stream.next_line()).await??.as_deref(),
        Some("{}")
    );
    let requests = [
        json!({"call":"auth_profiles.add_codex","args":{"name":"local"}}),
        json!({"call":"agents.add","args":{"name":"writer","provider":"local","instructions":"test"}}),
        json!({"call":"agents.set_profile","args":{"agent":"writer","profile":"local","extra":true}}),
        json!({"call":"dialogs.decide_exec","args":{"call":uuid::Uuid::nil(),"allow":true}}),
        json!({"call":"directory.get","request":"List"}),
        json!({"call":"AnswerStarted"}),
        json!({"call":"agents.bind","args":{"agent":"writer","profile":"local"}}),
        json!({"request":{"Profile":{"Bind":["writer","local"]}}}),
        json!({"call":"agents.set_profile","args":{"agent":"writer","profile":"local"}}),
        json!({"call":"directory.get"}),
    ];
    let input = requests
        .iter()
        .map(|v| format!("{v}\n"))
        .collect::<String>();
    let results = lines(&run(home, "--keep-alive", &input).await?);
    assert_eq!(results.len(), requests.len());
    assert_eq!(results[1]["reply"]["AgentAdded"], "writer");
    for result in &results[2..8] {
        assert_eq!(result["type"], "error");
    }
    assert!(results[3]["error"].as_str().unwrap().contains("approval"));
    let agents = &results[8]["reply"]["Directory"]["agent_settings"];
    assert_eq!(agents["writer"]["profile"], "local");
    assert_eq!(agents, &results[9]["reply"]["Directory"]["agent_settings"]);
    let update: Value = serde_json::from_str(&timeout(WAIT, stream.next_line()).await??.unwrap())?;
    assert_eq!(&update, agents);
    let snapshot = command(home)
        .args(["machine", "get", "agents"])
        .output()
        .await?;
    assert!(snapshot.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&snapshot.stdout)?, update);
    child.kill().await?;
    stop(host).await
}

#[tokio::test]
async fn rows_and_drafts_reach_a_client_that_joins_in_the_middle() -> Result<()> {
    use meissa_core::{MachineClient, Update, rows::MessageKind};
    let server = ClaudeServer::start().await?;
    let home = server.path();
    let host = start(home).await?;
    setup(&server).await?;
    let socket = home.join(".meissa/default.sock");
    let mut first = MachineClient::connect(&socket).await?;
    let dialog = first.dialogs().create("one").await?;
    let denied = first.rows().follow(dialog, None).await.unwrap_err();
    assert!(denied.to_string().contains("Turn rows on"), "{denied}");
    first.rows().sync(None).await?;
    first.rows().follow(dialog, None).await?;
    first.dialogs().send(dialog, "survive").await?;
    // The reply comes after the rows, so the message is already here.
    let mut sent = false;
    while let Some(update) = first.buffered() {
        if let Update::Rows(batch) = update {
            let mut rows = batch.feeds.into_iter().flat_map(|f| f.rows);
            sent |= rows.any(|r| r.text.as_deref() == Some("survive"));
        }
    }
    assert!(sent);

    /// Read until the draft reaches the given text, or until the answer.
    async fn read(client: &mut MachineClient, draft: &mut String, end: &str) -> Result<()> {
        timeout(WAIT, async {
            while draft != end {
                match client.next_update().await? {
                    Update::Draft(piece) => {
                        ensure!(piece.at == draft.len(), "Text was repeated or lost");
                        draft.push_str(&piece.text);
                    }
                    Update::Rows(batch) => {
                        for row in batch.feeds.into_iter().flat_map(|f| f.rows) {
                            if row.kind == MessageKind::Answer {
                                let text = row.text.context("An answer without text")?;
                                ensure!(text.starts_with(&*draft));
                                *draft = text;
                            }
                        }
                    }
                    _ => anyhow::bail!("Events are off for this client"),
                }
            }
            Ok(())
        })
        .await?
    }
    let mut a = String::new();
    read(&mut first, &mut a, "пр").await?;
    let mut second = MachineClient::connect(&socket).await?;
    second.rows().sync(None).await?;
    second.rows().follow(dialog, None).await?;
    let mut b = String::new();
    read(&mut second, &mut b, "пр").await?;
    server.release();
    read(&mut first, &mut a, "привет").await?;
    read(&mut second, &mut b, "привет").await?;
    stop(host).await
}

//! Every check drives real processes through the public CLI or SDK.
use anyhow::{Context, Result, ensure};
use remote_control_spike::{CallError, Code, sdk::Meissa};
use serde_json::{Value, json};
use std::{path::PathBuf, process::Stdio, time::Duration};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
};

struct Process {
    child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
}

impl Process {
    async fn wait_for(&mut self, text: &str) -> Result<()> {
        let search = async {
            while let Some(line) = self.stdout.next_line().await? {
                if line.contains(text) {
                    return Ok(());
                }
            }
            anyhow::bail!("Process ended before printing {text:?}")
        };
        tokio::time::timeout(Duration::from_secs(10), search)
            .await
            .with_context(|| format!("Never printed {text:?}"))?
    }

    async fn enter(&mut self, line: &str, expect: &str) -> Result<()> {
        self.stdin.write_all(format!("{line}\n").as_bytes()).await?;
        self.wait_for(expect).await
    }

    async fn kill(mut self) -> Result<()> {
        Ok(self.child.kill().await?)
    }
}

struct Spike {
    dir: TempDir,
    _machine: Process,
}

impl Spike {
    async fn start() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let mut machine = spawn(&dir, &["serve"])?;
        machine.wait_for("listening").await?;
        Ok(Self {
            dir,
            _machine: machine,
        })
    }

    fn socket(&self) -> PathBuf {
        self.dir.path().join("s")
    }

    async fn window(&self, name: &str) -> Result<Process> {
        let mut window = spawn(&self.dir, &["window", name])?;
        window.wait_for("draft \"\" rev 0").await?;
        Ok(window)
    }

    async fn cli(&self, args: &[&str]) -> Result<Result<Value, CallError>> {
        let output = command(&self.dir, args).output().await?;
        if output.status.success() {
            return Ok(Ok(serde_json::from_slice(&output.stdout)?));
        }
        let stderr = String::from_utf8(output.stderr)?;
        let body: Value = serde_json::from_str(&stderr).context(stderr)?;
        Ok(Err(serde_json::from_value(body["error"].clone())?))
    }

    async fn methods(&self, name: &str) -> Result<Vec<String>> {
        let catalog = self.cli(&["remote", name, "describe"]).await??;
        let actions = catalog["actions"].as_array().context("No actions")?;
        Ok(actions
            .iter()
            .map(|a| a["method"].as_str().unwrap().into())
            .collect())
    }

    async fn draft(&self, name: &str) -> Result<Value> {
        Ok(self
            .cli(&["remote", name, "call", "chat.getDraft"])
            .await??)
    }
}

fn command(dir: &TempDir, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_meissa-spike"));
    command
        .args(args)
        .env("MEISSA_SPIKE_SOCKET", dir.path().join("s"))
        .kill_on_drop(true);
    command
}

fn spawn(dir: &TempDir, args: &[&str]) -> Result<Process> {
    let mut child = command(dir, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap()).lines();
    Ok(Process {
        child,
        stdin,
        stdout,
    })
}

const SET: [&str; 2] = ["call", "chat.setDraft"];

#[tokio::test]
async fn a_call_reaches_its_named_window_while_another_is_active() -> Result<()> {
    let spike = Spike::start().await?;
    let mut phone = spike.window("phone").await?;
    let mut laptop = spike.window("laptop").await?;
    laptop.enter("laptop text", "rev 1").await?;
    let list = spike.cli(&["remotes"]).await??;
    let active: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .filter(|w| w["active"] == true)
        .collect();
    ensure!(active.len() == 1 && active[0]["name"] == "laptop", "{list}");

    let args = r#"{"text":"Привет","rev":0}"#;
    spike
        .cli(&["remote", "phone", SET[0], SET[1], args])
        .await??;
    phone.wait_for("draft \"Привет\" rev 1").await?;
    assert_eq!(
        spike.draft("phone").await?,
        json!({ "text": "Привет", "rev": 1 })
    );
    assert_eq!(
        spike.draft("laptop").await?,
        json!({ "text": "laptop text", "rev": 1 })
    );
    Ok(())
}

#[tokio::test]
async fn catalogs_differ_and_follow_live_changes() -> Result<()> {
    let spike = Spike::start().await?;
    let _phone = spike.window("phone").await?;
    let mut laptop = spike.window("laptop").await?;
    let toggle = String::from("sidebar.toggle");
    assert!(spike.methods("laptop").await?.contains(&toggle));
    assert!(!spike.methods("phone").await?.contains(&toggle));
    let call = ["remote", "laptop", "call", "sidebar.toggle"];
    assert_eq!(spike.cli(&call).await??, json!({ "visible": true }));

    laptop
        .enter("/off sidebar.toggle", "| chat.getDraft, chat.setDraft")
        .await?;
    assert!(!spike.methods("laptop").await?.contains(&toggle));
    assert_eq!(
        spike.cli(&call).await?.unwrap_err().code,
        Code::UnknownAction
    );

    laptop.enter("/on sidebar.toggle", "sidebar.toggle").await?;
    assert!(spike.methods("laptop").await?.contains(&toggle));
    assert_eq!(spike.cli(&call).await??, json!({ "visible": false }));
    Ok(())
}

#[tokio::test]
async fn an_old_revision_cannot_overwrite_newer_typing() -> Result<()> {
    let spike = Spike::start().await?;
    let mut phone = spike.window("phone").await?;
    phone.enter("typed later", "rev 1").await?;
    let old = r#"{"text":"old translation","rev":0}"#;
    let error = spike
        .cli(&["remote", "phone", SET[0], SET[1], old])
        .await?
        .unwrap_err();
    assert_eq!(error.code, Code::Stale);
    let bad = spike
        .cli(&["remote", "phone", SET[0], SET[1], r#"{"text":"x"}"#])
        .await?;
    assert_eq!(bad.unwrap_err().code, Code::InvalidArgs);
    assert_eq!(spike.draft("phone").await?["text"], "typed later");
    Ok(())
}

#[tokio::test]
async fn closing_mid_call_reports_an_unknown_outcome_without_redirecting() -> Result<()> {
    let spike = Spike::start().await?;
    let mut phone = spike.window("phone").await?;
    let _laptop = spike.window("laptop").await?;
    phone.enter("/hold", "holding").await?;
    let meissa = Meissa::connect(&spike.socket()).await?;
    let pinned = meissa.remote("phone").await?;
    let args = json!({ "text": "lost", "rev": 0 });

    let call = pinned.call("chat.setDraft", args.clone());
    let close = async {
        phone.wait_for("holding chat.setDraft").await?;
        phone.kill().await
    };
    let (result, closed) = tokio::join!(call, close);
    closed?;
    assert_eq!(result.unwrap_err().code, Code::OutcomeUnknown);
    assert_eq!(spike.draft("laptop").await?["rev"], 0);

    // A new window with the same name must not inherit the old address.
    let _new_phone = spike.window("phone").await?;
    let error = pinned.call("chat.setDraft", args).await.unwrap_err();
    assert_eq!(error.code, Code::UnknownTarget);
    assert_eq!(spike.draft("phone").await?["rev"], 0);
    Ok(())
}

#[tokio::test]
async fn cli_window_and_sdk_call_the_same_machine_action() -> Result<()> {
    let spike = Spike::start().await?;
    let mut phone = spike.window("phone").await?;
    let from_cli = spike.cli(&["machine", "call", "directory.get"]).await??;
    let meissa = Meissa::connect(&spike.socket()).await?;
    assert_eq!(
        meissa.machine().call("directory.get", json!({})).await?,
        from_cli
    );
    phone.enter("/machine directory.get", "\"trip\"").await?;
    Ok(())
}

#[tokio::test]
async fn overlapping_calls_get_their_own_replies() -> Result<()> {
    let spike = Spike::start().await?;
    let mut phone = spike.window("phone").await?;
    let _laptop = spike.window("laptop").await?;
    phone.enter("/hold", "holding").await?;
    let meissa = Meissa::connect(&spike.socket()).await?;
    let (slow, fast) = (
        meissa.remote("phone").await?,
        meissa.remote("laptop").await?,
    );
    let slow_call = slow.call("keyboard.toggle", json!({}));
    let rest = async {
        phone.wait_for("holding keyboard.toggle").await?;
        let fast = fast.call("chat.getDraft", json!({})).await?;
        phone.enter("/release", "ran keyboard.toggle").await?;
        anyhow::Ok(fast)
    };
    let (slow, fast) = tokio::join!(slow_call, rest);
    assert_eq!(slow?, json!({ "visible": true }));
    assert_eq!(fast?, json!({ "text": "", "rev": 0 }));
    Ok(())
}

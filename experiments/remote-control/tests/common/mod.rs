//! Real processes on a private socket.
#![allow(dead_code)]
use anyhow::{Context, Result};
use remote_control_spike::CallError;
use serde_json::Value;
use std::{path::PathBuf, process::Stdio, time::Duration};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
};

pub struct Process {
    child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
}

impl Process {
    pub async fn wait_for(&mut self, text: &str) -> Result<()> {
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

    pub async fn enter(&mut self, line: &str, expect: &str) -> Result<()> {
        self.stdin.write_all(format!("{line}\n").as_bytes()).await?;
        self.wait_for(expect).await
    }

    pub async fn kill(mut self) -> Result<()> {
        Ok(self.child.kill().await?)
    }
}

pub struct Spike {
    pub dir: TempDir,
    _machine: Process,
}

impl Spike {
    pub async fn start() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let mut machine = spawn(&dir, &["serve"])?;
        machine.wait_for("listening").await?;
        Ok(Self {
            dir,
            _machine: machine,
        })
    }

    pub fn socket(&self) -> PathBuf {
        self.dir.path().join("s")
    }

    pub async fn window(&self, name: &str) -> Result<Process> {
        let mut window = spawn(&self.dir, &["window", name])?;
        window.wait_for("draft \"\" rev 0").await?;
        Ok(window)
    }

    pub async fn cli(&self, args: &[&str]) -> Result<Result<Value, CallError>> {
        let output = command(&self.dir, args).output().await?;
        if output.status.success() {
            return Ok(Ok(serde_json::from_slice(&output.stdout)?));
        }
        let stderr = String::from_utf8(output.stderr)?;
        let body: Value = serde_json::from_str(&stderr).context(stderr)?;
        Ok(Err(serde_json::from_value(body["error"].clone())?))
    }

    pub async fn methods(&self, name: &str) -> Result<Vec<String>> {
        let catalog = self.cli(&["remote", name, "describe"]).await??;
        let actions = catalog["actions"].as_array().context("No actions")?;
        Ok(actions
            .iter()
            .map(|a| a["method"].as_str().unwrap().into())
            .collect())
    }

    pub async fn draft(&self, name: &str) -> Result<Value> {
        let state = self.cli(&["remote", name, "call", "state"]).await??;
        Ok(state["draft"].clone())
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

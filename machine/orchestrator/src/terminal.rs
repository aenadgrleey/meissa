//! Only approved, literal argument vectors reach this process boundary.
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    time::timeout,
};

const LIMIT: usize = 16 * 1024;
const DEADLINE: Duration = Duration::from_secs(15);

struct Group(Pid);
impl Drop for Group {
    fn drop(&mut self) {
        // Covers timeout, normal exit with descendants, and dropped provider futures.
        let _ = kill_process_group(self.0, Signal::KILL);
    }
}

async fn capture(mut pipe: impl AsyncRead + Unpin) -> std::io::Result<(String, bool)> {
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    let mut truncated = false;
    loop {
        let n = pipe.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        let keep = n.min(LIMIT - bytes.len());
        bytes.extend_from_slice(&buf[..keep]);
        truncated |= n > keep;
    }
    Ok((String::from_utf8_lossy(&bytes).into_owned(), truncated))
}

pub(crate) async fn run(cwd: &Path, argv: &[String]) -> Value {
    let child = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn();
    let Ok(mut child) = child else {
        return json!({"status":"spawn_failed"});
    };
    let _group = Group(Pid::from_raw(child.id().unwrap() as i32).unwrap());
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    match timeout(DEADLINE, async {
        tokio::try_join!(child.wait(), capture(stdout), capture(stderr))
    })
    .await
    {
        Ok(Ok((status, (out, a), (err, b)))) => {
            json!({"status":"exited","code":status.code(),"stdout":out,"stderr":err,"truncated":a||b})
        }
        Ok(Err(_)) => json!({"status":"io_error"}),
        Err(_) => json!({"status":"timeout"}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn arguments_are_literal_and_output_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let result = run(dir.path(), &["/bin/echo".into(), "$(touch marker)".into()]).await;
        assert_eq!(result["stdout"], "$(touch marker)\n");
        assert!(!dir.path().join("marker").exists());
        let result = run(
            dir.path(),
            &[
                "/usr/bin/head".into(),
                "-c".into(),
                "65536".into(),
                "/dev/zero".into(),
            ],
        )
        .await;
        assert_eq!(result["truncated"], true);
        assert_eq!(result["stdout"].as_str().unwrap().len(), LIMIT);
        let result = run(dir.path(), &["/usr/bin/env".into()]).await;
        assert!(
            result["stdout"]
                .as_str()
                .unwrap()
                .lines()
                .all(|l| l == "PATH=/usr/bin:/bin" || l == "LANG=C")
        );
    }
}

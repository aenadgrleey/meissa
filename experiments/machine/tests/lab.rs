use anyhow::{Result, ensure};
use provider_tests::ClaudeServer;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

async fn run(db: &Path, input: &str) -> Result<String> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_meissa-lab"))
        .arg(db)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .await?;
    let output = timeout(Duration::from_secs(30), child.wait_with_output()).await??;
    ensure!(
        output.status.success() && output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[tokio::test]
async fn empty_database_then_restart_and_switch() -> Result<()> {
    let server = ClaudeServer::start().await?;
    let db = server.path().join("lab.db");
    let setup = format!(
        "/provider personal claude {} {}/profile\n/agent one personal\n/agent two personal Be brief\n/new one\nfirst\n",
        Path::new(&server.launcher()).display(),
        server.path().display()
    );
    let out = run(&db, &setup).await?;
    assert!(out.contains("No agents") && out.contains("привет"), "{out}");
    let id = out.lines().find_map(|l| l.strip_prefix("Dialog ")).unwrap();
    let out = run(&db, &format!("/use {id}\nsecond\n/switch two\nnext\n")).await?;
    assert!(
        out.contains("again") && out.contains("Switched") && out.contains("привет"),
        "{out}"
    );
    let requests = server.prompts();
    assert_eq!(requests.len(), 4, "{requests:?}");
    assert_eq!(requests[1], "second");
    assert!(requests[2].starts_with("Summarize"));
    assert!(
        requests[3].contains("Be brief")
            && requests[3].contains("привет")
            && !requests[3].contains("second")
    );
    let out = run(&db, &format!("/use {id}\n/history\n")).await?;
    assert_eq!(out.matches("Answer:").count(), 3, "{out}");
    assert_eq!(server.prompts(), requests);
    let out = run(&db, &format!("/use {id}\n/switch one\nback\n")).await?;
    assert!(out.contains("Switched") && out.contains("привет"), "{out}");
    let requests = server.prompts();
    assert_eq!(requests.len(), 6);
    assert!(requests[5].contains("back") && !requests[5].contains("Be brief"));
    let db = rusqlite::Connection::open(db)?;
    let distinct: i64 = db.query_row(
        "SELECT count(DISTINCT json_extract(payload,'$.native')) FROM driver_checkpoints",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(distinct, 3);
    Ok(())
}

#[tokio::test]
async fn recover_after_process_death_without_resending() -> Result<()> {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let server = ClaudeServer::start().await?;
    let db = server.path().join("kill.db");
    let mut child = Command::new(env!("CARGO_BIN_EXE_meissa-lab"))
        .arg(&db)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let setup = format!(
        "/provider local claude {} {}/profile\n/agent one local\n/new one\nsurvive\n",
        Path::new(&server.launcher()).display(),
        server.path().display()
    );
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(setup.as_bytes())
        .await?;
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut bytes = Vec::new();
    timeout(Duration::from_secs(15), async {
        while !bytes.ends_with("пр".as_bytes()) {
            ensure!(
                output
                    .read_until(*"пр".as_bytes().last().unwrap(), &mut bytes)
                    .await?
                    > 0,
                "CLI exited"
            );
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let text = String::from_utf8(bytes)?;
    let id = text
        .lines()
        .find_map(|l| l.strip_prefix("Dialog "))
        .unwrap();
    child.kill().await?;
    server.release();
    timeout(Duration::from_secs(15), async {
        loop {
            let out = run(&db, &format!("/use {id}\n/retry\n/history\n")).await?;
            if out.contains("привет") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let out = run(&db, &format!("/use {id}\n/history\n")).await?;
    assert_eq!(out.matches("Answer: привет").count(), 1, "{out}");
    assert_eq!(server.prompts(), ["survive"]);
    Ok(())
}

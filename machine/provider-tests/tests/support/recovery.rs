use super::*;
use std::{fs, path::Path, time::Duration};
use tokio::{
    process::Command,
    time::{sleep, timeout},
};

async fn wait_for(file: &Path) -> Result<()> {
    timeout(Duration::from_secs(8), async {
        while !file.exists() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(())
}

// Run this same test in a separate process so killing the client also drops
// all adapter memory. The installed Claude writer is a grandchild of the test runner.
async fn client(dir: &Path) -> Result<()> {
    let session = session_claude::connect_with_binary(dir.join("launch").into_os_string());
    let mut events = session.subscribe(None)?;
    session.send(vec![Message::new("survive")]).await?;
    assert_eq!(next(&mut events).await?.event, Event::Started);
    let accepted = next(&mut events).await?;
    assert!(matches!(accepted.event, Event::Accepted(_)));
    assert!(matches!(
        next(&mut events).await?.event,
        Event::TextDelta(_)
    ));
    fs::write(dir.join("session"), session.id())?;
    fs::write(dir.join("cursor"), accepted.cursor.unwrap().as_str())?;
    fs::write(dir.join("ready"), "")?;
    sleep(Duration::from_secs(12)).await;
    anyhow::bail!("Test parent did not terminate client")
}

#[tokio::test]
async fn writer_finishes_after_client_is_killed() -> Result<()> {
    const CHILD: &str = "MEISSA_TEST_CHILD_DIR";
    if let Some(dir) = std::env::var_os(CHILD) {
        return client(Path::new(&dir)).await;
    }
    let fake = Claude::start().await?;
    let dir = fake.path();
    let mut child = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "recovery::writer_finishes_after_client_is_killed",
        ])
        .env(CHILD, dir)
        .kill_on_drop(true)
        .stdout(std::process::Stdio::null())
        .spawn()?;
    wait_for(&dir.join("ready")).await?;
    child.kill().await?;
    assert!(!child.wait().await?.success());
    let id = fs::read_to_string(dir.join("session"))?;
    let cursor = Cursor::from_saved(fs::read_to_string(dir.join("cursor"))?);

    // The CLI can buffer even the accepted input until it writes the reply.
    // A missing transcript or a pending input must both prevent resubmission.
    if let Ok(uncertain) = fake.resume(&id) {
        let mut pending = uncertain.subscribe(Some(cursor.clone()))?;
        assert!(pending.try_recv().is_err());
        assert!(uncertain.send(vec![Message::new("retry")]).await.is_err());
    }

    fake.release();
    timeout(Duration::from_secs(6), async {
        loop {
            if fake
                .resume(&id)
                .is_ok_and(|s| s.subscribe(None).unwrap().len() == 2)
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    let restored = fake.resume(&id)?;
    let mut events = restored.subscribe(Some(cursor))?;
    let answer = events.try_recv()?;
    assert_eq!(answer.event, Event::Answer("привет".into()));
    assert!(events.try_recv().is_err());
    assert_eq!(fake.prompts(), ["survive"]);
    // The subscription also receives fresh events from the resumed CLI.
    exchange(&*restored, &mut events, Message::new("second"), "again").await?;
    let latest = fake.resume(&id)?;
    let mut replay = latest.subscribe(answer.cursor)?;
    assert!(matches!(replay.try_recv()?.event, Event::Accepted(_)));
    assert_eq!(replay.try_recv()?.event, Event::Answer("again".into()));
    assert!(replay.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn missing_reply_blocks_dispatch_even_after_restart() -> Result<()> {
    let (fake, s) = claude_session().await?;
    let mut live = s.subscribe(None)?;
    let msg = Message::new("truncated");
    s.send(vec![msg.clone()]).await?;
    assert_eq!(next(&mut live).await?.event, Event::Started);
    let input = next(&mut live).await?;
    assert_eq!(input.event, Event::Accepted(msg.clone()));
    assert!(matches!(next(&mut live).await?.event, Event::TextDelta(_)));
    assert!(matches!(next(&mut live).await?.event, Event::Failed(_)));
    assert!(s.send(vec![Message::new("other")]).await.is_err());
    let id = s.id();
    drop(s);
    let resumed = fake.resume(&id)?;
    assert!(resumed.send(vec![msg]).await.is_err());
    assert!(resumed.send(vec![Message::new("other")]).await.is_err());
    assert!(resumed.subscribe(input.cursor)?.try_recv().is_err());
    assert_eq!(resumed.subscribe(None)?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn live_cursor_matches_transcript_and_invalid_files_fail_closed() -> Result<()> {
    let (fake, s) = claude_session().await?;
    let mut live = s.subscribe(None)?;
    let msg = Message::new("first");
    let end = exchange(&*s, &mut live, msg.clone(), "привет").await?;
    let id = s.id();
    drop(s);
    let path = fake.transcript(&id)?;
    let original = fs::read_to_string(&path)?;
    let answer = original
        .lines()
        .find(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["type"] == "assistant"
        })
        .unwrap();
    fs::write(&path, format!("{original}{answer}\n"))?;
    let restored = fake.resume(&id)?;
    assert!(restored.subscribe(Some(end))?.try_recv().is_err());
    assert!(restored.send(vec![msg]).await.is_err());
    assert_eq!(restored.subscribe(None)?.len(), 2);
    for broken in [
        String::new(),
        original.replace(&id, "foreign"),
        format!("{original}{{"),
        format!("{original}{{\"type\":\"system\",\"subtype\":\"compact_boundary\"}}\n"),
    ] {
        fs::write(&path, broken)?;
        assert!(fake.resume(&id).is_err());
    }
    fs::remove_file(path)?;
    assert!(fake.resume(&id).is_err());
    Ok(())
}

#[tokio::test]
async fn caller_misses_ack_and_result_but_transcript_recovers_both() -> Result<()> {
    let (server, s) = claude_session().await?;
    let msg = Message::new("first");
    // The observer only synchronizes the test. The client saves no events.
    let mut observer = s.subscribe(None)?;
    s.send(vec![msg.clone()]).await?;
    loop {
        match next(&mut observer).await?.event {
            Event::Finished => break,
            Event::Failed(err) => anyhow::bail!("{err}"),
            _ => (),
        }
    }
    let id = s.id();
    drop(s);
    let restored = server.resume(&id)?;
    let mut replay = restored.subscribe(None)?;
    let accepted = replay.try_recv()?;
    assert_eq!(accepted.event, Event::Accepted(msg.clone()));
    let answer = replay.try_recv()?;
    assert_eq!(answer.event, Event::Answer("привет".into()));
    assert!(replay.try_recv().is_err());
    assert!(restored.send(vec![msg]).await.is_err());
    let mut after_ack = restored.subscribe(accepted.cursor)?;
    assert_eq!(after_ack.try_recv()?, answer);
    assert!(after_ack.try_recv().is_err());
    assert_eq!(server.prompts(), ["first"]);
    Ok(())
}

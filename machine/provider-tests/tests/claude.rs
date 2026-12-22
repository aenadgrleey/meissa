use anyhow::{Context, Result, bail, ensure};
use dialog_segment::{Event, Message, OpenedSegment};

#[tokio::test]
#[ignore = "uses the current Claude Code subscription"]
async fn live_recall() -> Result<()> {
    let OpenedSegment {
        segment,
        events: mut stream,
    } = segment_claude::connect().await?;
    let nonce = uuid::Uuid::new_v4().to_string();
    let prompts = [
        format!("Memorize this UUID and reply only with the exact UUID: {nonce}"),
        "Repeat the previous UUID exactly. Output only that UUID.".into(),
    ];
    for prompt in prompts {
        segment.send(vec![Message::new(prompt)]).await?;
        let mut answer = None;
        let mut text = String::new();
        let mut count = 0;
        assert_eq!(stream.recv().await.unwrap().event, Event::Started);
        loop {
            match stream.recv().await.unwrap().event {
                Event::Accepted(_) => (),
                Event::TextDelta(d) => {
                    count += 1;
                    text.push_str(&d);
                }
                Event::Answer(s) => {
                    assert!(answer.replace(s).is_none());
                }
                Event::Finished => break,
                Event::Failed(e) => bail!("{e}"),
                _ => bail!("Unexpected event"),
            }
        }
        ensure!(
            text.trim() == nonce && answer.as_deref().map(str::trim) == Some(&nonce),
            "Recall or stream mismatch"
        );
        eprintln!("Verified {count} text deltas and one matching answer");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs a completed two-turn text-only Claude test transcript"]
async fn backfill() -> Result<()> {
    use dialog_segment::Cursor;
    let path = std::path::PathBuf::from(
        std::env::var_os("MEISSA_TEST_TRANSCRIPT").context("Missing test transcript")?,
    );
    let id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .context("Missing session ID")?
        .to_owned();
    let OpenedSegment {
        segment,
        events: mut stream,
    } = segment_claude::resume(id.clone(), &path, None)?;
    let mut replies = vec![];
    while let Ok(record) = stream.try_recv() {
        if matches!(record.event, Event::Answer(_)) {
            replies.push(record);
        }
    }
    ensure!(replies.len() == 2, "Expected two replies");
    let saved = replies[0]
        .cursor
        .as_ref()
        .context("Missing cursor")?
        .as_str()
        .to_owned();
    drop(stream);
    drop(segment);
    let mut after = segment_claude::resume(id, &path, Some(Cursor::from_saved(saved)))?.events;
    ensure!(
        matches!(after.try_recv()?.event, Event::Accepted(_)),
        "Missing second input"
    );
    ensure!(
        after.try_recv()? == replies[1],
        "Missing reply or unstable cursor"
    );
    ensure!(after.try_recv().is_err(), "Duplicate reply");
    Ok(())
}

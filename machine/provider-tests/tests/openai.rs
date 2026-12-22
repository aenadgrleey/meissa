use anyhow::{Context, Result, bail, ensure};
use dialog_segment::{Event, Message, OpenedSegment};

#[tokio::test]
#[ignore = "uses the signed-in ChatGPT subscription"]
async fn live_recall() -> Result<()> {
    let OpenedSegment {
        segment,
        mut events,
    } = segment_openai::connect().await?;
    let challenge = uuid::Uuid::new_v4().to_string();
    for (text, expected) in [
        (
            format!(
                "Remember the following UUID for this chat only: {challenge}. Respond with only the word READY."
            ),
            "READY",
        ),
        (
            "What was the UUID? Respond with only that exact UUID.".into(),
            challenge.as_str(),
        ),
    ] {
        segment.send(vec![Message::new(text)]).await?;
        let mut deltas = String::new();
        let mut answered = false;
        ensure!(events.recv().await.context("Closed")?.event == Event::Started);
        loop {
            let record = tokio::time::timeout(std::time::Duration::from_secs(120), events.recv())
                .await?
                .context("Closed")?;
            match record.event {
                Event::Accepted(_) => (),
                Event::TextDelta(s) if !answered => deltas.push_str(&s),
                Event::Answer(s) if !answered => {
                    ensure!(s.trim() == expected, "Unexpected answer");
                    ensure!(s == deltas, "Missing or inconsistent streaming");
                    answered = true;
                }
                Event::Finished if answered => break,
                Event::Failed(reason) => bail!("Request failed: {reason}"),
                _ => bail!("Unexpected event sequence"),
            }
        }
    }
    Ok(())
}

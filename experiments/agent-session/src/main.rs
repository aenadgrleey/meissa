use anyhow::{Context, Result, bail, ensure};
use dialog_segment::{Cursor, DialogSegment, Event, EventStream, Message, OpenedSegment};
use std::{
    io::{self, IsTerminal, Write},
    time::Duration,
};
use tokio::time::timeout;

fn print_text(text: &str) -> Result<()> {
    for ch in text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
    {
        print!("{ch}");
    }
    io::stdout().flush()?;
    Ok(())
}

struct Reply {
    text: String,
    deltas: usize,
    end: Cursor,
}

async fn receive(stream: &mut EventStream, show: bool) -> Result<Reply> {
    let mut started = false;
    let mut answer = None;
    let mut deltas = 0;
    let mut streamed = String::new();
    loop {
        let record = stream
            .recv()
            .await
            .context("Segment closed before completion")?;
        match record.event {
            Event::Started if !started => started = true,
            Event::Accepted(_) if started && answer.is_none() => (),
            Event::TextDelta(text) if started && answer.is_none() => {
                if show {
                    print_text(&text)?;
                }
                streamed.push_str(&text);
                deltas += 1;
            }
            Event::Answer(text) if started && answer.is_none() => {
                if show && streamed.is_empty() {
                    print_text(&text)?;
                }
                if !show {
                    ensure!(streamed == text, "Deltas differ from answer");
                }
                answer = Some((text, record.cursor.context("Missing answer cursor")?));
            }
            Event::Finished => {
                let (text, end) = answer.context("Missing answer")?;
                if show {
                    println!();
                }
                return Ok(Reply { text, deltas, end });
            }
            Event::Cancelled => bail!("Cancelled"),
            Event::Failed(reason) => bail!("Segment failed: {reason}"),
            _ => bail!("Unexpected event order"),
        }
    }
}

async fn ask(
    segment: &dyn DialogSegment,
    stream: &mut EventStream,
    text: String,
    show: bool,
) -> Result<Reply> {
    segment.send(vec![Message::new(text)]).await?;
    tokio::select! {
        result = timeout(Duration::from_secs(180),receive(stream,show)) => match result {
            Ok(reply) => reply,
            Err(_) => {segment.cancel().await?; bail!("Timed out");}
        },
        _ = tokio::signal::ctrl_c() => {
            segment.cancel().await?;
            bail!("Cancellation requested");
        }
    }
}

async fn check(opened: OpenedSegment) -> Result<()> {
    let segment = opened.segment.as_ref();
    let token = uuid::Uuid::new_v4().to_string();
    let mut live = opened.events;
    let first = ask(segment, &mut live, format!("Remember this test UUID for the next message: {token}. Reply only with the UUID, no formatting."), false).await?;
    ensure!(
        first.text.trim() == token && first.deltas > 0,
        "First response mismatch"
    );
    let second = ask(
        segment,
        &mut live,
        "Repeat the previous test UUID exactly. No other text.".into(),
        false,
    )
    .await?;
    ensure!(
        second.text.trim() == token && second.deltas > 0,
        "Recall failed"
    );
    live.seek(Some(first.end))?;
    let mut replay = live;
    let (user, copy) = timeout(Duration::from_secs(2), async {
        (replay.recv().await, replay.recv().await)
    })
    .await?;
    ensure!(
        matches!(
            user.context("Missing replay input")?.event,
            Event::Accepted(_)
        ),
        "Replay input mismatch"
    );
    let copy = copy.context("Missing replay answer")?;
    ensure!(
        copy.cursor == Some(second.end) && copy.event == Event::Answer(second.text),
        "Replay mismatch"
    );
    println!(
        "PASS: two replies, {} + {} deltas, UUID recalled, exclusive cursor replay matched",
        first.deltas, second.deltas
    );
    Ok(())
}

async fn connect(backend: &str) -> Result<OpenedSegment> {
    match backend {
        "openai" => segment_openai::connect().await,
        "claude" => segment_claude::connect().await,
        _ => bail!("Choose openai or claude"),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    const USAGE: &str = "Usage: session-cli <openai|claude> [--check]
Send one message per line. Use /new for a fresh segment or /exit to quit.
--check sends two live requests to verify streaming, recall and replay.";
    let backend = args.next().context(USAGE)?;
    if matches!(backend.as_str(), "-h" | "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    let mode = args.next();
    ensure!(
        matches!(mode.as_deref(), None | Some("--check")) && args.next().is_none(),
        "Expected only --check or no option"
    );
    let opened = connect(&backend).await?;
    if mode.is_some() {
        return check(opened).await;
    }
    let OpenedSegment {
        mut segment,
        events: mut live,
    } = opened;
    let interactive = io::stdin().is_terminal();
    loop {
        if interactive {
            eprint!("{backend} > ");
        }
        let mut line = String::new();
        if io::stdin().read_line(&mut line)? == 0 || line.trim() == "/exit" {
            break;
        }
        if line.trim() == "/new" {
            OpenedSegment {
                segment,
                events: live,
            } = connect(&backend).await?;
            continue;
        }
        if !line.trim().is_empty() {
            ask(segment.as_ref(), &mut live, line.trim().to_owned(), true).await?;
        }
    }
    Ok(())
}

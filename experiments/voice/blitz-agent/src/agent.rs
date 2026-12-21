use crate::{intents::Action, protocol::*};
use anyhow::{Result, ensure};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{mpsc, oneshot},
    time::{Duration, sleep},
};

pub struct Command {
    pub action: Action,
    pub reply: Option<oneshot::Sender<Result<()>>>,
}

fn decide(screen: &Screen) -> Option<Action> {
    let e = &screen.elements;
    if !screen.intents.contains_key("stop_auto") {
        return None;
    }
    let degrees = |id: &str| e.get(id)?.text.strip_suffix(" °C")?.parse::<i32>().ok();
    let intent = match degrees("living.temperature")?.cmp(&degrees("living.target")?) {
        std::cmp::Ordering::Less => "increase",
        std::cmp::Ordering::Greater => "decrease",
        std::cmp::Ordering::Equal => return None,
    };
    screen
        .intents
        .contains_key(intent)
        .then(|| Action::simple(screen.rev, intent))
}

pub async fn local(mut session: Session, tx: mpsc::Sender<Command>, pace: Duration) -> Result<()> {
    let mut screen = Screen::default();
    loop {
        if !screen.apply(session.update()) {
            ensure!(screen.apply(session.get_screen()), "cannot resync screen");
        }
        if let Some(action) = decide(&screen) {
            tokio::select! {
                changed=session.changed()=>{changed?;continue}
                _=sleep(pace)=>{}
            }
            // Host validates the revision again when it consumes this command.
            tx.send(Command {
                action,
                reply: None,
            })
            .await?;
        }
        session.changed().await?;
    }
}

async fn request(
    line: &str,
    session: &mut Session,
    tx: &mpsc::Sender<Command>,
) -> Result<Option<Message>> {
    let reply = match serde_json::from_str::<Request>(line)? {
        Request::GetScreen {} => session.get_screen(),
        Request::GetUiState {} => session.get_ui_state(),
        Request::Dispatch(action) => {
            let (send, recv) = oneshot::channel();
            tx.send(Command {
                action,
                reply: Some(send),
            })
            .await?;
            recv.await??;
            return Ok(None);
        }
    };
    Ok(Some(reply))
}

pub async fn external(
    stream: UnixStream,
    mut session: Session,
    tx: mpsc::Sender<Command>,
) -> Result<()> {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    let mut message = session.get_screen();
    loop {
        let mut bytes = serde_json::to_vec(&message)?;
        bytes.push(b'\n');
        write.write_all(&bytes).await?;
        // No new base is used until the preceding write has completed.
        message = loop {
            tokio::select! {
                changed=session.changed()=>{changed?;break session.update()}
                line=lines.next_line()=>{
                    let Some(line)=line? else{return Ok(())};
                    match request(&line,&mut session,&tx).await {
                        Ok(Some(reply))=>break reply,
                        Ok(None)=>continue,
                        Err(e)=>break session.error(e.to_string()),
                    }
                }
            }
        };
    }
}

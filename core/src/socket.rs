use crate::{ExecPrompt, Reply, Request};
use anyhow::{Context, Result, bail, ensure};
use dialog_events::{DialogEvent, Envelope, Publication};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{collections::VecDeque, io::ErrorKind, path::Path};
use tokio::net::UnixStream;
use tokio_util::codec::{Framed, LinesCodec};

const MAX_FRAME: usize = 16 * 1024 * 1024;

fn verify_peer(stream: &UnixStream) -> Result<()> {
    ensure!(
        stream.peer_cred()?.uid() == rustix::process::geteuid().as_raw(),
        "Meissa socket belongs to another user"
    );
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub enum Frame<T = DialogEvent> {
    Ready { has_agents: bool },
    Result(Result<Reply, String>),
    Event(Publication<T>),
    Approval(ExecPrompt),
}

pub enum Update {
    Event(Envelope),
    Approval(ExecPrompt),
}

// LinesCodec keeps partial input across cancelled select branches.
pub struct Connection(Framed<UnixStream, LinesCodec>);
impl Connection {
    pub fn new(stream: UnixStream) -> Result<Self> {
        verify_peer(&stream)?;
        Ok(Self(Framed::new(
            stream,
            LinesCodec::new_with_max_length(MAX_FRAME),
        )))
    }
    pub async fn read<T: DeserializeOwned>(&mut self) -> Result<Option<T>> {
        self.0
            .next()
            .await
            .transpose()?
            .map(|line| serde_json::from_str(&line).context("Invalid Meissa frame"))
            .transpose()
    }
    pub async fn write(&mut self, message: &impl Serialize) -> Result<()> {
        let line = serde_json::to_string(message)?;
        ensure!(line.len() <= MAX_FRAME, "Meissa frame exceeds 16 MiB");
        self.0.send(line).await?;
        Ok(())
    }
}

/// One outstanding operation per socket. Streaming events may precede its reply.
pub struct MeissaClient {
    socket: Connection,
    pending: VecDeque<Update>,
    pub has_agents: bool,
}

impl MeissaClient {
    pub async fn connect(path: &Path) -> Result<Self> {
        let stream = UnixStream::connect(path).await.map_err(|err| {
            let reason = match err.kind() {
                ErrorKind::NotFound | ErrorKind::ConnectionRefused => format!(
                    "Cannot connect to Meissa at {}. Start it with: meissa --machine",
                    path.display()
                ),
                _ => format!("Cannot open Meissa socket at {}", path.display()),
            };
            anyhow::Error::from(err).context(reason)
        })?;
        let mut socket = Connection::new(stream)?;
        let Some(Frame::Ready { has_agents }) = socket.read::<Frame>().await? else {
            bail!("Missing Meissa greeting")
        };
        Ok(Self {
            socket,
            pending: VecDeque::new(),
            has_agents,
        })
    }

    async fn receive(&mut self) -> Result<Frame> {
        self.socket.read().await?.context("Machine disconnected")
    }

    pub async fn request(&mut self, op: Request) -> Result<Reply> {
        self.socket.write(&op).await?;
        loop {
            match self.receive().await? {
                Frame::Event(event) => self.pending.push_back(Update::Event(event.into())),
                Frame::Approval(prompt) => self.pending.push_back(Update::Approval(prompt)),
                Frame::Result(reply) => return reply.map_err(anyhow::Error::msg),
                Frame::Ready { .. } => bail!("Unexpected Meissa greeting"),
            }
        }
    }

    pub async fn next_update(&mut self) -> Result<Update> {
        if let Some(event) = self.pending.pop_front() {
            return Ok(event);
        }
        match self.receive().await? {
            Frame::Event(event) => Ok(Update::Event(event.into())),
            Frame::Approval(prompt) => Ok(Update::Approval(prompt)),
            _ => bail!("Unexpected Meissa reply"),
        }
    }

    pub async fn next_event(&mut self) -> Result<Envelope> {
        match self.next_update().await? {
            Update::Event(event) => Ok(event),
            Update::Approval(_) => bail!("Unexpected approval request"),
        }
    }
}

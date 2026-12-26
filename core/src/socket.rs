use crate::{Directory, ExecPrompt, Interaction, Reply};
use anyhow::{Context, Result, bail, ensure};
use dialog_events::{
    DialogEvent, Envelope, Publication,
    rows::{Batch, Draft, Views},
};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{collections::VecDeque, io::ErrorKind, path::Path};
use tokio::{net::UnixStream, sync::mpsc};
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
    Directory(Directory),
    Rows(Batch),
    Views(Views),
    Draft(Draft),
}

pub enum Update {
    Event(Envelope),
    Approval(ExecPrompt),
    Directory(Directory),
    Rows(Batch),
    Views(Views),
    Draft(Draft),
}

impl Frame {
    fn update(self) -> Result<Update> {
        Ok(match self {
            Self::Event(event) => Update::Event(event.into()),
            Self::Approval(prompt) => Update::Approval(prompt),
            Self::Directory(list) => Update::Directory(list),
            Self::Rows(batch) => Update::Rows(batch),
            Self::Views(views) => Update::Views(views),
            Self::Draft(draft) => Update::Draft(draft),
            Self::Ready { .. } | Self::Result(_) => bail!("Unexpected Meissa reply"),
        })
    }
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

/// The host side accepts only public requests, never journal facts.
pub enum ServerConnection {
    Socket(Connection),
    Local {
        requests: mpsc::Receiver<Interaction>,
        frames: mpsc::Sender<Frame>,
    },
}

impl ServerConnection {
    pub async fn read(&mut self) -> Result<Option<Interaction>> {
        match self {
            Self::Socket(socket) => socket.read().await,
            Self::Local { requests, .. } => Ok(requests.recv().await),
        }
    }

    pub async fn write(&mut self, frame: Frame) -> Result<()> {
        match self {
            Self::Socket(socket) => socket.write(&frame).await,
            Self::Local { frames, .. } => frames
                .send(frame)
                .await
                .map_err(|_| anyhow::anyhow!("Client disconnected")),
        }
    }
}

enum Transport {
    Socket(Connection),
    Local {
        requests: mpsc::Sender<Interaction>,
        frames: mpsc::Receiver<Frame>,
    },
}

impl Transport {
    async fn receive(&mut self) -> Result<Frame> {
        match self {
            Self::Socket(socket) => socket.read().await?,
            Self::Local { frames, .. } => frames.recv().await,
        }
        .context("Machine disconnected")
    }
    async fn send(&mut self, request: Interaction) -> Result<()> {
        match self {
            Self::Socket(socket) => socket.write(&request).await,
            Self::Local { requests, .. } => requests
                .send(request)
                .await
                .map_err(|_| anyhow::anyhow!("Machine disconnected")),
        }
    }
}

pub fn local_pair() -> (
    impl Future<Output = Result<MachineClient>>,
    ServerConnection,
) {
    let (tx, requests) = mpsc::channel(1);
    let (frames, rx) = mpsc::channel(32);
    (
        MachineClient::start(Transport::Local {
            requests: tx,
            frames: rx,
        }),
        ServerConnection::Local { requests, frames },
    )
}

/// One raw connection to Machine, for programs and for the Remote client.
/// It has one outstanding operation. Streaming events may precede its reply.
pub struct MachineClient {
    transport: Option<Transport>,
    pending: VecDeque<Update>,
    pub has_agents: bool,
}

impl MachineClient {
    const CLOSED: &'static str = "Machine request interrupted, reconnect before continuing";

    pub async fn connect(path: &Path) -> Result<Self> {
        let stream = UnixStream::connect(path).await.map_err(|err| {
            let reason = match err.kind() {
                ErrorKind::NotFound | ErrorKind::ConnectionRefused => format!(
                    "Cannot connect to Meissa at {}. Start it with: meissa machine serve",
                    path.display()
                ),
                _ => format!("Cannot open Meissa socket at {}", path.display()),
            };
            anyhow::Error::from(err).context(reason)
        })?;
        Self::start(Transport::Socket(Connection::new(stream)?)).await
    }

    async fn start(mut transport: Transport) -> Result<Self> {
        let Frame::Ready { has_agents } = transport.receive().await? else {
            bail!("Missing Meissa greeting")
        };
        Ok(Self {
            transport: Some(transport),
            pending: VecDeque::new(),
            has_agents,
        })
    }

    /// False once the connection broke or a request was dropped half way.
    pub fn is_open(&self) -> bool {
        self.transport.is_some()
    }

    pub(crate) fn discard_old_snapshots(&mut self) {
        self.pending.retain(|u| !matches!(u, Update::Directory(_)));
    }

    pub(crate) async fn exchange(&mut self, op: Interaction) -> Result<Reply> {
        // Replies have no IDs. Dropping an in-flight exchange must also drop
        // the connection so its late result cannot satisfy another request.
        let mut transport = self.transport.take().context(Self::CLOSED)?;
        transport.send(op).await?;
        loop {
            match transport.receive().await? {
                Frame::Result(reply) => {
                    self.transport = Some(transport);
                    return reply.map_err(anyhow::Error::msg);
                }
                frame => self.pending.push_back(frame.update()?),
            }
        }
    }

    /// Safe to cancel while waiting for an update, including in a select loop.
    pub async fn next_update(&mut self) -> Result<Update> {
        let transport = self.transport.as_mut().context(Self::CLOSED)?;
        if let Some(event) = self.pending.pop_front() {
            return Ok(event);
        }
        match transport.receive().await {
            Ok(frame) => frame.update(),
            Err(error) => {
                self.transport = None;
                Err(error)
            }
        }
    }

    /// An update that came before the last reply, without waiting for a new one.
    pub fn buffered(&mut self) -> Option<Update> {
        self.pending.pop_front()
    }

    pub async fn next_event(&mut self) -> Result<Envelope> {
        match self.next_update().await? {
            Update::Event(event) => Ok(event),
            Update::Approval(_) => bail!("Unexpected approval request"),
            _ => bail!("Use next_update for subscriptions"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn check_cancelled_call(
        client: impl Future<Output = Result<MachineClient>>,
        mut peer: ServerConnection,
    ) -> Result<()> {
        peer.write(Frame::Ready { has_agents: false }).await?;
        let mut client = client.await?;

        // Wait for delivery, then drop the caller before the peer can reply.
        tokio::select! {
            request = peer.read() => assert!(matches!(request?, Some(Interaction::WatchDirectory))),
            _ = client.dispatch(Interaction::WatchDirectory) => panic!("No reply was sent"),
        }
        let _ = peer.write(Frame::Result(Ok(Reply::Submitted))).await;
        let error = client.dispatch(Interaction::List).await.unwrap_err();
        assert!(error.to_string().contains("reconnect"));
        assert!(client.next_update().await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn cancelled_call_cannot_leak_its_reply_to_the_next_call() -> Result<()> {
        let (client, server) = local_pair();
        check_cancelled_call(client, server).await?;
        let (a, b) = UnixStream::pair()?;
        check_cancelled_call(
            MachineClient::start(Transport::Socket(Connection::new(a)?)),
            ServerConnection::Socket(Connection::new(b)?),
        )
        .await
    }
}

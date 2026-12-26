//! Machine methods, subscriptions and embedded host.
use crate::session::Session;
use anyhow::Result;
pub use dialog_orchestrator::{Envelope, Event, ProviderError, pauses_provider};
use dialog_orchestrator::{MachineOrchestrator, MachineStore};
pub use meissa_core::{
    Access, AgentSettings, Directory, ExecPrompt, Interaction, MachineInput,
    MeissaClient as Client, Observer, ProfileCommand, Projection, ProviderInfo, Registration,
    Reply, Request, SessionEvent, Setting, Subscription, Turn, Update, api, describe,
    describe_group, rows,
};
use meissa_core::{Connection, ServerConnection};
use std::path::Path;
use tokio::{
    net::UnixStream,
    task::{JoinHandle, JoinSet},
};
use tokio_util::sync::CancellationToken;

pub struct Machine {
    store: MachineStore,
    shutdown: CancellationToken,
    runner: JoinHandle<Result<()>>,
    sessions: JoinSet<Result<()>>,
}

impl Machine {
    /// Open a trusted database on the current Tokio runtime. Pending work can resume.
    pub fn open(database: &Path) -> Result<Self> {
        let store = MachineStore::open(database)?;
        let shutdown = CancellationToken::new();
        let runner = tokio::spawn(MachineOrchestrator::new(store.clone()).run(shutdown.clone()));
        Ok(Self {
            store,
            shutdown,
            runner,
            sessions: JoinSet::new(),
        })
    }

    fn attach(&mut self, peer: ServerConnection) {
        while self.sessions.try_join_next().is_some() {}
        self.sessions
            .spawn(Session::new(self.store.clone()).serve(peer));
    }

    /// A typed, bounded in-process connection. No listener or JSON encoding.
    pub async fn client(&mut self) -> Result<Client> {
        let (client, peer) = meissa_core::local_pair();
        self.attach(peer);
        client.await
    }

    /// Attach a Unix peer after verifying its effective user ID.
    pub fn accept(&mut self, stream: UnixStream) -> Result<()> {
        self.attach(ServerConnection::Socket(Connection::new(stream)?));
        Ok(())
    }

    /// Monitor the orchestrator. Once this returns, drop the Machine.
    pub async fn wait(&mut self) -> Result<()> {
        (&mut self.runner).await?
    }

    pub async fn shutdown(mut self) -> Result<()> {
        self.sessions.shutdown().await;
        self.shutdown.cancel();
        self.wait().await
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

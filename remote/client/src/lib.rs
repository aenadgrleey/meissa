//! What a screen works with. `storage` shows data and keeps it current, `actor`
//! asks Machine to change it. Loading, versions, holes and reconnecting stay in
//! here, so every device shares one implementation.
//!
//! ```no_run
//! # async fn example() -> anyhow::Result<()> {
//! use meissa_client::{Channel, MeissaClient};
//! let client = MeissaClient::open(Channel::Socket("meissa.sock".into())).await?;
//! let dialog = client.actor.create_dialog("writer").await?;
//! let mut chat = client.storage.messages(dialog, 50);
//! client.actor.send(dialog, "hello").await?;
//! loop {
//!     println!("{:?}", chat.next().await?.rows);
//! }
//! # }
//! ```
mod actor;
mod live;
mod schema;
mod storage;
mod worker;

pub use actor::Actor;
pub use dialog_events::{
    DialogId, Segment,
    rows::{
        Agent, Dialog, DialogSettings, Key, Message, MessageKind, MessageStatus, Notice, Profile,
        WAITING,
    },
};
pub use live::Live;
pub use meissa_core::{Interaction, MachineClient, Reply};
pub use storage::{ALL, Rows, Storage};

use anyhow::Result;
use std::path::PathBuf;
use worker::Handle;

/// How this device reaches Machine.
pub enum Channel {
    /// A Unix socket on the same computer. The client reconnects by itself.
    Socket(PathBuf),
    /// Machine inside this process. It cannot come back once it is gone.
    Embedded(MachineClient),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Connection {
    Online,
    /// What is already loaded stays readable. The text says why.
    Offline(String),
}

/// Cheap to clone. The connection closes when the last clone and the last
/// `Live` value are gone.
#[derive(Clone)]
pub struct MeissaClient {
    pub storage: Storage,
    pub actor: Actor,
    handle: Handle,
}

impl MeissaClient {
    /// The first connection has to succeed. Later ones are made again.
    pub async fn open(channel: Channel) -> Result<Self> {
        let handle = Handle::open(channel).await?;
        Ok(Self {
            storage: Storage(handle.clone()),
            actor: Actor(handle.clone()),
            handle,
        })
    }

    pub fn connection(&self) -> Live<Connection> {
        Live::new(&self.handle, |state| Ok(state.connection.clone()))
    }
}

#[cfg(test)]
mod tests;

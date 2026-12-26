//! What a screen can ask for. Only Machine changes data, so every action needs
//! a connection. When it returns, the rows it has changed are in the storage.
use crate::worker::Handle;
use anyhow::Result;
use meissa_core::{Interaction, Reply};

/// Has a method for every client event of `schema/meissa.yaml`.
#[derive(Clone)]
pub struct Actor(pub(crate) Handle);

impl Actor {
    /// Any request, for callers that do not know it in advance.
    pub async fn run(&self, request: Interaction) -> Result<Reply> {
        self.0.call(request).await
    }
}

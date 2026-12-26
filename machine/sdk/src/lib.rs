#![doc = include_str!("../README.md")]
mod session;

pub mod machine;

// Keep the original paths available to existing Machine clients.
pub use machine::{
    Access, AgentSettings, Client as MeissaClient, Directory, Envelope, Event, ExecPrompt,
    Interaction, Machine, Observer, Projection, ProviderError, Reply, Request, Setting,
    Subscription, Turn, Update, api, describe, describe_group, pauses_provider,
};

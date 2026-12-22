#![doc = include_str!("../README.md")]
mod session;

pub mod machine;

// Keep the original paths available to existing Machine clients.
pub use machine::{
    Access, AgentSettings, Client as MeissaClient, Directory, Envelope, Event, ExecPrompt,
    Interaction, Machine, MachineInput, Observer, ProfileCommand, Projection, ProviderError,
    ProviderInfo, Registration, Reply, Request, SessionEvent, Setting, Subscription, Turn, Update,
    api, describe, describe_group, pauses_provider,
};

//! Local dialog scheduling and recovery. Clients append commands to DialogStore
//! and follow its committed log. A single orchestrator owns all dispatch decisions.
mod driver;
mod orchestrator;
mod policy;
mod projection;
mod registry;
mod schema;
mod store;

pub use dialog_events::ProviderErrorKind as ProviderError;
pub use dialog_events::{
    DialogEvent, DialogId, Envelope, EventId, FailureReason, Kind, MachineId, ProviderErrorKind,
    Recipient, Recipients, RejectionReason, Retention, Scope, Timestamp,
};
pub use orchestrator::DialogOrchestrator;
pub use policy::{Pauses, shared as pauses_provider};
pub use registry::{Agent, AgentRegistry, ProviderConfig, ProviderRegistry};
pub use store::{DialogStore, Event, Record, Segment};

#[cfg(test)]
mod tests;

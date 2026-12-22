//! Machine scheduling and recovery. Clients append commands to MachineStore
//! and follow its committed log. A single orchestrator owns all dispatch decisions.
mod clock;
mod decide;
mod driver;
mod exec;
mod executor;
mod terminal;
pub use exec::{Approval, ExecRegistration};
mod orchestrator;
mod policy;
mod projection;
mod registry;
mod scheduling;
mod schema;
mod store;

pub use dialog_events::ProviderErrorKind as ProviderError;
pub use dialog_events::{
    DialogEvent, DialogId, Envelope, EventId, FailureReason, Kind, MachineId, ProviderErrorKind,
    Recipient, Recipients, RejectionReason, Retention, Scope, Timestamp,
};
pub use orchestrator::MachineOrchestrator;
pub use policy::ProviderAvailability as Pauses;
pub use policy::{ProviderAvailability, shared as pauses_provider};
pub use registry::{Agent, AgentRegistry, ProviderConfig, ProviderRegistry};
pub use store::{Event, EventStore, MachineStore, ProjectionStore, Record, Segment};

#[cfg(test)]
mod tests;

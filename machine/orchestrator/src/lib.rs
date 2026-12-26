//! Machine scheduling and recovery. Clients append commands to MachineStore
//! and follow its committed log. A single orchestrator owns all dispatch decisions.
mod auth;
pub use auth::{AuthAccess, AuthAction, AuthProvider, LocalAuth, UsageSnapshot};
pub use dialog_events::{
    Account, AuthError, AuthProfileEvent, AuthProfileId, AuthProfileState, AuthStatus, LimitSource,
    UsageLimit,
};
mod clock;
mod decide;
mod dialog;
mod driver;
mod exec;
mod executor;
mod terminal;
pub use exec::{Approval, ExecRegistration};
mod orchestrator;
mod policy;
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
pub use registry::{Agent, AgentRegistry, AuthProfile, ProviderConfig, ProviderRegistry};
pub use store::{
    Drafts, Event, EventStore, MachineStore, ProjectionStore, Record, RowReader, Segment,
};

#[cfg(test)]
mod tests;

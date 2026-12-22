//! Every variant declares its kind, scope and retention.
//!
//! ```compile_fail
//! #[derive(dialog_events::Event)]
//! enum MissingScope { #[kind(fact)] #[retention(durable)] Answer }
//! ```
//! ```compile_fail
//! #[derive(dialog_events::Event)]
//! enum MissingRetention { #[kind(fact)] #[scope(remotes)] Answer }
//! ```
//! ```compile_fail
//! #[derive(dialog_events::Event)]
//! enum MissingKind { #[scope(remotes)] #[retention(ephemeral)] Answer }
//! ```
//! ```compile_fail
//! #[derive(dialog_events::Event)]
//! enum InvalidScope { #[kind(fact)] #[scope(devices)] #[retention(durable)] Answer }
//! ```
//! ```compile_fail
//! #[derive(dialog_events::Event)]
//! enum EmptyScope { #[kind(fact)] #[scope()] #[retention(durable)] Answer }
//! ```
//! ```compile_fail
//! #[derive(dialog_events::Event)]
//! enum DuplicateScope { #[kind(fact)] #[scope(remotes,remotes)] #[retention(durable)] Answer }
//! ```
//! ```compile_fail
//! #[derive(dialog_events::Event)]
//! enum InvalidRetention { #[kind(fact)] #[scope(remotes)] #[retention(temporary)] Answer }
//! ```
//! ```compile_fail
//! #[derive(dialog_events::Event)]
//! enum Duplicate { #[kind(fact)] #[kind(command)] #[scope(remotes)] #[retention(durable)] Answer }
//! ```
//! ```compile_fail
//! #[derive(dialog_events::Event)]
//! #[export_interactions(invalid)]
//! enum Invalid {
//!     #[kind(fact)] #[scope(owner_machine)] #[retention(durable)]
//!     #[interaction]
//!     Answer,
//! }
//! ```
//! ```compile_fail
//! #[derive(dialog_events::Event)]
//! #[export_interactions(invalid)]
//! enum Invalid {
//!     #[kind(feedback)] #[scope(owner_machine)] #[retention(ephemeral)]
//!     #[interaction]
//!     Accepted,
//! }
//! ```
extern crate self as dialog_events;
mod auth;
mod session;
pub use auth::*;
pub use event_derive::Event;
use serde::{Deserialize, Serialize};
pub use session::{SessionEvent, Turn};
use uuid::Uuid;

pub type EventId = Uuid;
pub type DialogId = Uuid;
/// Unix milliseconds. Zero means an unknown timestamp in a pre-envelope journal.
pub type Timestamp = i64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Command,
    Fact,
    Feedback,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    OwnerMachine,
    OtherMachines,
    Remotes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retention {
    Durable,
    Ephemeral,
}

pub type MachineId = Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Recipient {
    Machine(MachineId),
    Remote(Uuid),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Recipients {
    #[default]
    InScope,
    Only(Vec<Recipient>),
}

impl Recipient {
    pub fn scope(self, owner: MachineId) -> Scope {
        match self {
            Self::Machine(id) if id == owner => Scope::OwnerMachine,
            Self::Machine(_) => Scope::OtherMachines,
            Self::Remote(_) => Scope::Remotes,
        }
    }
    fn valid(self) -> bool {
        match self {
            Self::Machine(id) | Self::Remote(id) => !id.is_nil(),
        }
    }
}

impl Recipients {
    pub fn valid_for(&self, owner: MachineId, event: &DialogEvent) -> bool {
        if owner.is_nil() {
            return false;
        }
        match self {
            Self::InScope => true,
            Self::Only(ids) => {
                !ids.is_empty()
                    && ids
                        .iter()
                        .all(|to| to.valid() && event.scope().contains(&to.scope(owner)))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Segment {
    pub id: Uuid,
    pub agent: String,
}

/// Only the error category and retry timing can leave Machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum ProviderErrorKind {
    AuthenticationRequired,
    UsageLimitReached { resets_at: Option<i64> },
    RateLimited { retry_after: Option<u64> },
    Unavailable,
    ContextOverflow,
    DeliveryUnknown,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum RejectionReason {
    NoActiveGeneration,
    AlreadyCancelling,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum FailureReason {
    CancellationNotConfirmed,
}

#[derive(Clone, Debug, Serialize, Deserialize, Event, schemars::JsonSchema)]
#[export_interactions(dialog_interactions)]
pub enum DialogEvent {
    #[kind(fact)]
    #[scope(owner_machine)]
    #[retention(durable)]
    AuthProfile(AuthProfileEvent),
    #[kind(fact)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    SendStopped,

    /// Create a dialog with the specified agent and return its ID.
    #[kind(command)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    #[interaction]
    #[method(create)]
    #[reply(Selected)]
    #[input(NewDialog(agent: String) => Uuid::new_v4(), (Segment { id: Uuid::new_v4(), agent }))]
    Created(Segment),
    /// Queue an agent switch after earlier messages. The next agent may receive a summary of the conversation.
    #[kind(command)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    #[interaction]
    #[method(switch_agent)]
    #[reply(SwitchQueued)]
    #[input(SwitchAgent(dialog: DialogId, agent: String) => dialog, (Segment { id: Uuid::new_v4(), agent }))]
    Switch(Segment),
    /// Queue a message in the dialog and return its message ID.
    #[kind(command)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    #[interaction]
    #[method(send)]
    #[reply(Queued)]
    #[input(Send(dialog: DialogId, text: String) => dialog, (Uuid::new_v4(), text))]
    Message(Uuid, String),
    /// Request cancellation of the active generation in this dialog.
    #[kind(command)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    #[interaction]
    Cancel,
    /// Retry blocked work or check uncertain delivery without resending the pending request.
    #[kind(command)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    #[interaction]
    Retry,
    /// Clear the profile's send pause. Stopped dialogs still require an explicit retry.
    #[kind(command)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    #[interaction]
    #[service(AuthProfiles)]
    #[method(resume)]
    #[input(ResumeProvider(name: String) => Uuid::nil(), (name))]
    ResumeProvider(String),

    #[kind(fact)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    ProviderFailed {
        provider: String,
        error: ProviderErrorKind,
        /// Unix seconds, matching the provider reset time.
        retry_at: Option<i64>,
    },
    #[kind(fact)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    AnswerStarted { segment: Uuid, messages: Vec<Uuid> },
    #[kind(fact)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    SummaryStarted {
        segment: Uuid,
        covers_up_to: EventId,
    },
    #[kind(fact)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    Answer { text: String },
    #[kind(fact)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    SummaryFinished { covers_up_to: EventId },
    #[kind(fact)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    Switched,
    #[kind(fact)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    Cancelled,
    #[kind(fact)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    DeliveryUncertain { segment: Uuid },

    #[kind(feedback)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    CommandAccepted,
    #[kind(feedback)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    CommandRejected { reason: RejectionReason },
    #[kind(feedback)]
    #[scope(owner_machine, remotes)]
    #[retention(durable)]
    CommandFailed { reason: FailureReason },

    #[kind(fact)]
    #[scope(owner_machine, remotes)]
    #[retention(ephemeral)]
    AnswerDelta { text: String },
    #[kind(fact)]
    #[scope(owner_machine, remotes)]
    #[retention(ephemeral)]
    ToolCallStarted {
        call_id: Uuid,
        name: String,
        description: String,
    },
    #[kind(fact)]
    #[scope(owner_machine, remotes)]
    #[retention(ephemeral)]
    ToolCallFinished { call_id: Uuid },

    #[kind(fact)]
    #[scope(owner_machine, other_machines)]
    #[retention(durable)]
    AgentConfigurationChanged { agent: String },

    // Replay only. These formats include local sequence numbers or diagnostic text.
    #[kind(fact)]
    #[scope(owner_machine)]
    #[retention(durable)]
    #[serde(rename = "Dispatched", skip_serializing)]
    LegacyStart {
        segment: Uuid,
        inputs: Vec<i64>,
        summary_for: Option<i64>,
    },
    #[kind(fact)]
    #[scope(owner_machine)]
    #[retention(durable)]
    #[serde(skip_serializing)]
    Failed(String),
    #[kind(fact)]
    #[scope(owner_machine)]
    #[retention(durable)]
    #[serde(skip_serializing)]
    Uncertain(String),
}

/// Both channels carry the same envelope. Only durable records have a sequence.
#[derive(Clone, Debug)]
pub struct Envelope {
    pub id: EventId,
    pub dialog: DialogId,
    pub owner_machine: MachineId,
    pub recipients: Recipients,
    pub created_at: Timestamp,
    pub caused_by: Option<EventId>,
    pub event: DialogEvent,
}

#[derive(Clone, Debug)]
pub struct Record {
    pub seq: i64,
    pub envelope: Envelope,
}

/// Only this redacted envelope crosses a client boundary.
#[derive(Debug, Serialize, Deserialize)]
pub struct Publication<T = DialogEvent> {
    pub id: EventId,
    pub dialog: DialogId,
    pub owner_machine: MachineId,
    pub recipient: Recipient,
    pub created_at: Timestamp,
    pub caused_by: Option<EventId>,
    pub event: T,
}

impl From<Publication> for Envelope {
    fn from(p: Publication) -> Self {
        Self {
            id: p.id,
            dialog: p.dialog,
            owner_machine: p.owner_machine,
            recipients: Recipients::Only(vec![p.recipient]),
            created_at: p.created_at,
            caused_by: p.caused_by,
            event: p.event,
        }
    }
}

impl Envelope {
    /// Use the same recipient filter for typed clients and serialized publications.
    pub fn into_publication(self, to: Recipient) -> Option<Publication> {
        self.for_publication(to)?;
        Some(Publication {
            id: self.id,
            dialog: self.dialog,
            owner_machine: self.owner_machine,
            recipient: to,
            created_at: self.created_at,
            caused_by: self.caused_by,
            event: self.event,
        })
    }
    /// The caller must authenticate and authorize the peer independently.
    pub fn for_publication(&self, to: Recipient) -> Option<Publication<&DialogEvent>> {
        if self.event.scope() == [Scope::OwnerMachine]
            || !to.valid()
            || !self.recipients.valid_for(self.owner_machine, &self.event)
            || !self.event.scope().contains(&to.scope(self.owner_machine))
            || matches!(&self.recipients, Recipients::Only(ids) if !ids.contains(&to))
            || (self.event.kind() == Kind::Feedback && self.caused_by.is_none())
        {
            return None;
        }
        Some(Publication {
            id: self.id,
            dialog: self.dialog,
            owner_machine: self.owner_machine,
            recipient: to,
            created_at: self.created_at,
            caused_by: self.caused_by,
            event: &self.event,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(event: DialogEvent) -> Envelope {
        Envelope {
            id: Uuid::new_v4(),
            dialog: Uuid::new_v4(),
            owner_machine: Uuid::new_v4(),
            recipients: Recipients::InScope,
            created_at: 1,
            caused_by: None,
            event,
        }
    }

    #[test]
    fn only_explicitly_allowed_roles_can_receive_an_event() {
        let mut r = sample(DialogEvent::Cancel);
        let owner = Recipient::Machine(r.owner_machine);
        let remote = Recipient::Remote(Uuid::new_v4());
        let other = Recipient::Machine(Uuid::new_v4());
        assert_eq!(r.event.kind(), Kind::Command);
        assert_eq!(r.event.retention(), Retention::Durable);
        assert!(r.for_publication(owner).is_some());
        assert!(r.for_publication(remote).is_some());
        assert!(r.for_publication(other).is_none());
        assert!(r.for_publication(Recipient::Remote(Uuid::nil())).is_none());
        r.recipients = Recipients::Only(vec![other]);
        assert!(r.for_publication(other).is_none());
        r.recipients = Recipients::Only(vec![remote]);
        assert!(r.for_publication(remote).is_some());
        assert!(
            r.for_publication(Recipient::Remote(Uuid::new_v4()))
                .is_none()
        );
        r.recipients = Recipients::Only(vec![]);
        assert!(r.for_publication(remote).is_none());
        r.event = DialogEvent::Failed("private".into());
        r.recipients = Recipients::InScope;
        assert_eq!(r.event.scope(), [Scope::OwnerMachine]);
        assert!(r.for_publication(remote).is_none());
        assert!(r.for_publication(owner).is_none());
    }

    #[test]
    fn progress_is_live_and_restricted_to_the_dialog_owner_and_remotes() {
        let call_id = Uuid::new_v4();
        for event in [
            DialogEvent::AnswerDelta { text: "hi".into() },
            DialogEvent::ToolCallStarted {
                call_id,
                name: "exec".into(),
                description: "test".into(),
            },
            DialogEvent::ToolCallFinished { call_id },
        ] {
            assert_eq!(event.scope(), [Scope::OwnerMachine, Scope::Remotes]);
            assert_eq!(event.retention(), Retention::Ephemeral);
            assert_eq!(event.kind(), Kind::Fact);
        }
    }
}

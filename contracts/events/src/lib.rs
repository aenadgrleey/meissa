//! Records of the journal and the rows made of them. `schema/meissa.yaml`
//! declares both.
mod auth;
pub mod rows;
pub use auth::*;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub type EventId = Uuid;
pub type DialogId = Uuid;
/// Unix milliseconds.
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

include!(concat!(env!("OUT_DIR"), "/journal.rs"));

/// One finished exchange, given to a new dialog as context.
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    pub user: String,
    pub assistant: String,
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
        r.event = DialogEvent::AuthProfile(AuthProfileEvent::Deleted {
            profile_id: "private".into(),
        });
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

//! One dialog as the scheduler sees it, read from the projection tables.
//! It holds identities and flags, never message text.
use crate::EventId;
use anyhow::{Context, Result, ensure};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Message(Uuid),
    Switch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pending {
    pub seq: i64,
    /// The event that queued this command.
    pub id: EventId,
    pub command: Command,
    /// Taken by the current attempt.
    pub working: bool,
}

/// What a single provider request handles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Batch {
    pub inputs: Vec<i64>,
    pub summary_for: Option<EventId>,
    pub cause: EventId,
}

/// A start or answer event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Mark {
    pub seq: i64,
    pub id: EventId,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Dialog {
    pub segment: Uuid,
    /// The request without a confirmed result.
    pub attempt: Option<Mark>,
    /// The last answered request and its answer in this segment.
    pub last_start: Option<i64>,
    pub answer: Option<Mark>,
    pub summary: Option<EventId>,
    pub blocked: bool,
    // A queued send met a closed profile while a reply was in flight.
    // Finishing that reply or refreshing the profile must not release the queue.
    pub stop_pending: bool,
    pub profile_paused: bool,
    pub profile_stopped: bool,
    pub cancels: Vec<EventId>,
    pub accepted_cancel: Option<EventId>,
    /// Messages and switches without a result, in order.
    pub queue: Vec<Pending>,
}

impl Dialog {
    /// The exact selection of the current attempt.
    pub fn attempt_batch(&self) -> Result<Batch> {
        let count = self.queue.iter().take_while(|p| p.working).count();
        ensure!(self.attempt.is_some() && count > 0, "Missing attempt");
        match self.queue[0].command {
            Command::Switch => self.summary_batch(),
            Command::Message(_) => Ok(self.batch(count)),
        }
    }

    /// A later message may already be queued after the selected ones.
    pub fn message_batch(&self, ids: &[Uuid]) -> Result<Batch> {
        ensure!(
            !ids.is_empty()
                && ids.len() <= self.queue.len()
                && self
                    .queue
                    .iter()
                    .zip(ids)
                    .all(|(p, id)| p.command == Command::Message(*id)),
            "Answer batch differs from queued messages"
        );
        Ok(self.batch(ids.len()))
    }

    pub fn summary_batch(&self) -> Result<Batch> {
        let first = self.queue.first().context("Missing agent switch")?;
        ensure!(first.command == Command::Switch, "Expected agent switch");
        let answer = self.answer.context("Missing summary boundary")?;
        Ok(Batch {
            summary_for: Some(answer.id),
            ..self.batch(1)
        })
    }

    fn batch(&self, count: usize) -> Batch {
        Batch {
            inputs: self.queue[..count].iter().map(|p| p.seq).collect(),
            summary_for: None,
            cause: self.queue[0].id,
        }
    }
}

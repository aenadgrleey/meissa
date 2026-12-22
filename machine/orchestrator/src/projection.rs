use crate::EventId;
use crate::store::{Event, Record, Segment};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize)]
pub struct Batch {
    pub inputs: Vec<i64>,
    pub summary_for: Option<EventId>,
    pub cause: EventId,
}

#[derive(Serialize, Deserialize)]
pub struct Flight {
    pub start: i64,
    pub id: EventId,
    pub batch: Batch,
}

/// The scheduler needs identities and switch targets, never message text.
#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Command {
    Message(Uuid),
    Switch(Segment),
}

#[derive(Debug)]
pub(super) struct Pending {
    pub seq: i64,
    pub id: EventId,
    pub command: Command,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Projection {
    pub segment: Option<Segment>,
    pub last_start: Option<i64>,
    pub summary: Option<EventId>,
    pub last_answer_id: Option<EventId>,
    // Queue rows point into the journal. Only the prefix needed by a transition
    // is loaded when projecting a write.
    #[serde(skip)]
    pub(super) pending: VecDeque<Pending>,
    // Cancellation must reach a busy dialog even when messages are waiting.
    pub pending_cancels: Vec<EventId>,
    pub accepted_cancel: Option<EventId>,
    pub flight: Option<Flight>,
    pub blocked: bool,
    // A queued send encountered a closed profile while a reply was in flight.
    // Finishing that reply or refreshing the profile must not release the queue.
    #[serde(default)]
    pub stop_pending: bool,
    pub last_answer: i64,
    pub switched: bool,
}
/// Changes to the journal references maintained alongside the compact state.
pub(super) enum QueueChange {
    None,
    Append,
    Answer(Vec<i64>),
    Discard(Vec<i64>),
    Switch(i64),
}

impl Projection {
    pub(super) fn apply(&mut self, record: Record) -> Result<QueueChange> {
        let mut change = QueueChange::None;
        let seq = record.seq;
        let id = record.envelope.id;
        if let Some(command) = record.envelope.caused_by {
            match &record.envelope.event {
                Event::CommandAccepted => {
                    if let Some(i) = self.pending_cancels.iter().position(|id| *id == command) {
                        self.pending_cancels.remove(i);
                        self.accepted_cancel = Some(command);
                    }
                }
                Event::CommandRejected { .. } | Event::CommandFailed { .. } | Event::Cancelled => {
                    self.pending_cancels.retain(|id| *id != command);
                    if self.accepted_cancel == Some(command) {
                        self.accepted_cancel = None;
                    }
                }
                _ => {}
            }
        }
        match record.envelope.event {
            Event::Created(segment) => self.segment = Some(segment),
            Event::Message(message, _) => {
                self.pending.push_back(Pending {
                    seq,
                    id,
                    command: Command::Message(message),
                });
                change = QueueChange::Append;
            }
            Event::Switch(segment) => {
                self.pending.push_back(Pending {
                    seq,
                    id,
                    command: Command::Switch(segment),
                });
                change = QueueChange::Append;
            }
            Event::AnswerStarted { segment, messages } => {
                let batch = self.message_batch(&messages)?;
                self.start(id, seq, segment, batch)?;
            }
            Event::SummaryStarted {
                segment,
                covers_up_to,
            } => {
                let batch = self.summary_batch()?;
                ensure!(
                    batch.summary_for == Some(covers_up_to),
                    "Unexpected summary boundary"
                );
                self.start(id, seq, segment, batch)?;
            }
            Event::LegacyStart {
                segment,
                inputs,
                summary_for,
            } => {
                let batch = if let Some(seq) = summary_for {
                    ensure!(seq == self.last_answer, "Legacy summary boundary mismatch");
                    self.summary_batch()?
                } else {
                    self.message_prefix(inputs.len())?
                };
                ensure!(batch.inputs == inputs, "Legacy batch differs from queue");
                self.start(id, seq, segment, batch)?;
            }
            Event::Answer { .. } => {
                // Older journals have no causal links. When present, the answer
                // must name the exact start before we consume its queue prefix.
                let f = self
                    .flight
                    .take_if(|attempt| {
                        attempt.batch.summary_for.is_none()
                            && record
                                .envelope
                                .caused_by
                                .is_none_or(|start| start == attempt.id)
                    })
                    .context("Answer without a matching start")?;
                self.last_start = Some(f.start);
                self.pending.drain(..f.batch.inputs.len());
                change = QueueChange::Answer(f.batch.inputs);
                self.last_answer = seq;
                self.last_answer_id = Some(id);
                self.blocked = false;
            }
            Event::SummaryFinished { covers_up_to } => {
                ensure!(
                    self.flight.as_ref().and_then(|f| f.batch.summary_for) == Some(covers_up_to),
                    "Summary boundary mismatch"
                );
                self.summary = Some(id);
                change = self.switch()?;
            }
            Event::Switched => change = self.switch()?,
            Event::ProviderFailed { error, .. } => {
                // Keep the exact selection for reconciliation only. Definite rejection
                // releases the selection but leaves every message in the queue.
                if !matches!(error, crate::ProviderErrorKind::DeliveryUnknown) {
                    self.flight = None;
                }
                self.blocked = !crate::policy::shared(&error)
                    || matches!(
                        error,
                        crate::ProviderError::UsageLimitReached { .. }
                            | crate::ProviderError::AuthenticationRequired
                    );
            }
            Event::SendStopped => {
                self.blocked = true;
                self.stop_pending = false;
            }
            Event::AuthProfile(_) | Event::ResumeProvider(_) => {}
            Event::Cancelled | Event::Failed(_) => {
                if let Some(f) = self.flight.take() {
                    if f.batch.summary_for.is_some() {
                        self.blocked = true
                    } else {
                        self.pending.drain(..f.batch.inputs.len());
                        change = QueueChange::Discard(f.batch.inputs);
                    }
                } else {
                    self.blocked = true;
                }
            }
            Event::CommandAccepted
            | Event::CommandRejected { .. }
            | Event::CommandFailed { .. } => {}
            Event::DeliveryUncertain { .. } | Event::Uncertain(_) => self.blocked = true,
            Event::Retry => {
                self.blocked = false;
                self.stop_pending = false;
            }
            // Legacy cancellations have no causal feedback and cannot target new work.
            Event::Cancel if record.envelope.created_at != 0 => self.pending_cancels.push(id),
            Event::Cancel => {}
            Event::AgentConfigurationChanged { .. }
            | Event::AnswerDelta { .. }
            | Event::ToolCallStarted { .. }
            | Event::ToolCallFinished { .. } => {
                anyhow::bail!("Unexpected event in dialog projection")
            }
        }
        Ok(change)
    }
    fn start(&mut self, id: EventId, start: i64, segment: Uuid, batch: Batch) -> Result<()> {
        ensure!(
            self.segment.as_ref().map(|s| s.id) == Some(segment),
            "Wrong segment"
        );
        ensure!(self.flight.is_none(), "Overlapping batch");
        self.flight = Some(Flight { id, start, batch });
        Ok(())
    }

    fn switch(&mut self) -> Result<QueueChange> {
        let record = self.pending.pop_front().context("Missing agent switch")?;
        let Command::Switch(segment) = record.command else {
            anyhow::bail!("Expected agent switch")
        };
        self.segment = Some(segment);
        self.flight = None;
        self.last_start = None;
        self.last_answer = 0;
        self.last_answer_id = None;
        self.switched = true;
        self.stop_pending = false;
        self.blocked = false;
        Ok(QueueChange::Switch(record.seq))
    }

    pub(crate) fn pending(&self) -> impl Iterator<Item = &Pending> {
        self.pending.iter()
    }

    // A later message may already be queued when the start record arrives.
    pub(crate) fn message_batch(&self, ids: &[Uuid]) -> Result<Batch> {
        let batch = self.message_prefix(ids.len())?;
        ensure!(
            self.pending
                .iter()
                .zip(ids)
                .all(|(r, id)| matches!(&r.command, Command::Message(mid) if mid == id)),
            "Answer batch differs from queued messages"
        );
        Ok(batch)
    }

    fn message_prefix(&self, count: usize) -> Result<Batch> {
        ensure!(
            count > 0 && count <= self.pending.len(),
            "Invalid batch size"
        );
        let mut inputs = Vec::with_capacity(count);
        for record in self.pending.iter().take(count) {
            let Command::Message(..) = &record.command else {
                anyhow::bail!("Batch crosses an agent switch")
            };
            inputs.push(record.seq);
        }
        Ok(Batch {
            inputs,
            summary_for: None,
            cause: self.pending[0].id,
        })
    }

    pub(crate) fn summary_batch(&self) -> Result<Batch> {
        let record = self.pending.front().context("Missing agent switch")?;
        ensure!(
            matches!(record.command, Command::Switch(_)),
            "Expected agent switch"
        );
        let answer = self.last_answer_id.context("Missing summary boundary")?;
        Ok(Batch {
            inputs: vec![record.seq],
            summary_for: Some(answer),
            cause: record.id,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_preserves_the_attempt_and_later_messages() -> Result<()> {
        let mut p = Projection::default();
        let dialog = Uuid::new_v4();
        let segment = Uuid::new_v4();
        let message = Uuid::new_v4();
        let later = Uuid::new_v4();
        let owner_machine = Uuid::new_v4();
        let mut seq = 0;
        let mut record = |event| {
            seq += 1;
            Record {
                seq,
                envelope: crate::Envelope {
                    id: Uuid::new_v4(),
                    owner_machine,
                    recipients: Default::default(),
                    created_at: 0,
                    caused_by: None,
                    dialog,
                    event,
                },
            }
        };

        p.apply(record(Event::Created(Segment {
            id: segment,
            agent: "a".into(),
        })))?;
        assert!(p.pending().next().is_none());
        p.apply(record(Event::Message(message, "first".into())))?;
        assert_eq!(p.pending().count(), 1);
        p.apply(record(Event::AnswerStarted {
            segment,
            messages: vec![message],
        }))?;
        assert!(!p.blocked && p.flight.is_some());

        p.apply(record(Event::DeliveryUncertain { segment }))?;
        p.apply(record(Event::Message(later, "second".into())))?;
        assert!(p.blocked);
        p.apply(record(Event::Retry))?;
        assert!(!p.blocked && p.flight.is_some());
        assert_eq!(p.flight.as_ref().unwrap().batch.inputs, [2]);
        let mut stale = record(Event::Answer {
            text: "stale".into(),
        });
        stale.envelope.caused_by = Some(Uuid::new_v4());
        assert!(p.apply(stale).is_err());
        assert_eq!(p.pending().count(), 2);
        let mut answer = record(Event::Answer { text: "ok".into() });
        answer.envelope.caused_by = Some(p.flight.as_ref().unwrap().id);
        p.apply(answer)?;
        assert_eq!(p.pending().count(), 1);
        assert_eq!(p.message_batch(&[later])?.inputs, [5]);
        Ok(())
    }

    #[test]
    fn switches_are_batch_boundaries_even_without_messages() {
        let mut p = Projection::default();
        let dialog = Uuid::new_v4();
        let seg = || Segment {
            id: Uuid::new_v4(),
            agent: "a".into(),
        };
        let last = seg();
        let msg = || Event::Message(Uuid::new_v4(), "hi".into());
        for (i, event) in [
            Event::Created(seg()),
            Event::Switch(seg()),
            Event::Switch(last.clone()),
            msg(),
            msg(),
            msg(),
            Event::Switch(seg()),
            msg(),
        ]
        .into_iter()
        .enumerate()
        {
            p.apply(Record {
                seq: i as i64,
                envelope: crate::Envelope {
                    id: Uuid::new_v4(),
                    owner_machine: Uuid::new_v4(),
                    recipients: Default::default(),
                    created_at: 0,
                    caused_by: None,
                    dialog,
                    event,
                },
            })
            .unwrap();
        }
        assert!(p.message_prefix(1).is_err());
        p.switch().unwrap();
        p.switch().unwrap();
        assert_eq!(p.segment.as_ref().unwrap().id, last.id);
        assert_eq!(p.message_prefix(3).unwrap().inputs, [3, 4, 5]);
        assert!(p.message_prefix(4).is_err());
    }
}

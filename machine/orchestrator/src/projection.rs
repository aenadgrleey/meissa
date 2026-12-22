use crate::EventId;
use crate::store::{Event, Record, Segment};
use anyhow::{Context, Result, ensure};
use dialog_segment::Message;
use std::{collections::VecDeque, sync::Arc};
use uuid::Uuid;

#[derive(Clone)]
enum Request {
    Text(Message),
    Switch(Segment),
}

#[derive(Clone)]
pub struct Batch {
    pub inputs: Vec<i64>,
    pub messages: Vec<Message>,
    pub summary_for: Option<EventId>,
    pub cause: EventId,
}

#[derive(Clone)]
pub struct Flight {
    pub start: i64,
    pub id: EventId,
    pub batch: Batch,
}

#[derive(Default)]
pub struct Projection {
    pub segment: Option<Segment>,
    pub last_start: Option<i64>,
    pub summary: Option<EventId>,
    pub last_answer_id: Option<EventId>,
    pub history: Arc<Vec<(Vec<String>, String)>>,
    pending: VecDeque<(i64, EventId, Request)>,
    pub flight: Option<Flight>,
    pub blocked: bool,
    pub last_answer: i64,
}
impl Projection {
    pub fn apply(&mut self, record: Record) -> Result<()> {
        let seq = record.seq;
        let record = record.envelope;
        match record.event {
            Event::Created(segment) => self.segment = Some(segment),
            Event::Message(id, text) => {
                self.pending
                    .push_back((seq, record.id, Request::Text(Message { id, text })))
            }
            Event::Switch(segment) => {
                self.pending
                    .push_back((seq, record.id, Request::Switch(segment)))
            }
            Event::AnswerStarted { segment, messages } => {
                self.start(record.id, seq, segment, messages.len(), None)?;
                let flight = self.flight.as_ref().unwrap();
                ensure!(
                    flight.batch.messages.iter().map(|m| m.id).eq(messages),
                    "Answer batch differs from queued messages"
                );
            }
            Event::SummaryStarted {
                segment,
                covers_up_to,
            } => {
                self.start(record.id, seq, segment, 1, Some(covers_up_to))?;
            }
            Event::LegacyStart {
                segment,
                inputs,
                summary_for,
            } => {
                let boundary = if let Some(seq) = summary_for {
                    ensure!(seq == self.last_answer, "Legacy summary boundary mismatch");
                    Some(self.last_answer_id.context("Missing answer")?)
                } else {
                    None
                };
                self.start(record.id, seq, segment, inputs.len(), boundary)?;
                ensure!(
                    self.flight.as_ref().unwrap().batch.inputs == inputs,
                    "Legacy batch differs from queue"
                );
            }
            Event::Answer { text } => {
                let f = self
                    .flight
                    .take()
                    .context("Answer without a matching start")?;
                ensure!(f.batch.summary_for.is_none(), "Answer during summarization");
                self.last_start = Some(f.start);
                self.pending.drain(..f.batch.inputs.len());
                Arc::make_mut(&mut self.history)
                    .push((f.batch.messages.into_iter().map(|m| m.text).collect(), text));
                self.last_answer = seq;
                self.last_answer_id = Some(record.id);
                self.blocked = false;
            }
            Event::SummaryFinished { covers_up_to } => {
                ensure!(
                    self.flight.as_ref().and_then(|f| f.batch.summary_for) == Some(covers_up_to),
                    "Summary boundary mismatch"
                );
                self.summary = Some(record.id);
                self.switch()?;
            }
            Event::Switched => self.switch()?,
            Event::ProviderFailed { error, .. } => {
                // Keep the exact selection for reconciliation only. Definite rejection
                // releases the selection but leaves every message in the queue.
                if !matches!(error, crate::ProviderErrorKind::DeliveryUnknown) {
                    self.flight = None;
                }
                self.blocked = !crate::policy::shared(&error);
            }
            Event::ResumeProvider(_) => {}
            Event::Cancelled | Event::Failed(_) => {
                if let Some(f) = self.flight.take() {
                    if f.batch.summary_for.is_some() {
                        self.blocked = true
                    } else {
                        self.pending.drain(..f.batch.inputs.len());
                    }
                } else {
                    self.blocked = true;
                }
            }
            Event::CommandAccepted
            | Event::CommandRejected { .. }
            | Event::CommandFailed { .. } => {}
            Event::DeliveryUncertain { .. } | Event::Uncertain(_) => self.blocked = true,
            Event::Retry => self.blocked = false,
            Event::Cancel => {}
            Event::AgentConfigurationChanged { .. }
            | Event::AnswerDelta { .. }
            | Event::ToolCallStarted { .. }
            | Event::ToolCallFinished { .. } => {
                anyhow::bail!("Unexpected event in dialog projection")
            }
        }
        Ok(())
    }
    fn start(
        &mut self,
        id: EventId,
        start: i64,
        segment: Uuid,
        count: usize,
        summary_for: Option<EventId>,
    ) -> Result<()> {
        ensure!(
            self.segment.as_ref().map(|s| s.id) == Some(segment),
            "Wrong segment"
        );
        ensure!(
            self.flight.is_none() && count > 0,
            "Invalid or overlapping batch"
        );
        // A message may have arrived after selection but before the start event.
        let mut batch = self.select_batch().context("Missing queued batch")?;
        ensure!(
            batch.summary_for == summary_for && batch.inputs.len() >= count,
            "Unexpected batch boundary"
        );
        batch.inputs.truncate(count);
        batch.messages.truncate(count);
        self.flight = Some(Flight { id, start, batch });
        Ok(())
    }
    fn switch(&mut self) -> Result<()> {
        let Some((_, _, Request::Switch(segment))) = self.pending.pop_front() else {
            anyhow::bail!("Missing agent switch")
        };
        self.segment = Some(segment);
        self.flight = None;
        self.last_start = None;
        self.last_answer = 0;
        self.last_answer_id = None;
        self.history = Default::default();
        self.blocked = false;
        Ok(())
    }
    pub fn has_work(&self) -> bool {
        !self.blocked && !self.pending.is_empty()
    }
    pub fn first_command(&self) -> Option<EventId> {
        self.pending.front().map(|(_, id, _)| *id)
    }
    pub fn select_batch(&self) -> Option<Batch> {
        let cause = self.first_command()?;
        let mut inputs = Vec::new();
        let mut messages = Vec::new();
        for (seq, _, r) in &self.pending {
            match r {
                Request::Text(m) => {
                    inputs.push(*seq);
                    messages.push(m.clone());
                }
                Request::Switch(_) if inputs.is_empty() => {
                    if self.history.is_empty() {
                        return None;
                    }
                    return Some(Batch {
                        inputs: vec![*seq],
                        messages: vec![Message::new(
                            "Summarize this dialog for the next agent. Include decisions, user intent and open questions. Omit secrets.",
                        )],
                        summary_for: self.last_answer_id,
                        cause,
                    });
                }
                Request::Switch(_) => break,
            }
        }
        Some(Batch {
            inputs,
            messages,
            summary_for: None,
            cause,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert!(p.select_batch().is_none());
        p.switch().unwrap();
        p.switch().unwrap();
        assert_eq!(p.segment.as_ref().unwrap().id, last.id);
        assert_eq!(p.select_batch().unwrap().inputs, [3, 4, 5]);
    }
}

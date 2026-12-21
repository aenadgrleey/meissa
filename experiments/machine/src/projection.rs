use crate::store::{Event, Record, Segment};
use anyhow::{Context, Result, ensure};
use dialog_segment::Message;
use std::collections::VecDeque;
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
    pub summary_for: Option<i64>,
}

#[derive(Clone)]
pub struct Flight {
    pub start: i64,
    pub batch: Batch,
}

#[derive(Default)]
pub struct Projection {
    pub segment: Option<Segment>,
    pub last_start: Option<i64>,
    pub summary: Option<String>,
    pub history: Vec<(Vec<String>, String)>,
    pending: VecDeque<(i64, Request)>,
    pub flight: Option<Flight>,
    pub blocked: bool,
    pub last_answer: i64,
}
impl Projection {
    pub fn apply(&mut self, record: Record) -> Result<()> {
        match record.event {
            Event::Created(segment) => self.segment = Some(segment),
            Event::Message(id, text) => self
                .pending
                .push_back((record.seq, Request::Text(Message { id, text }))),
            Event::Switch(segment) => self
                .pending
                .push_back((record.seq, Request::Switch(segment))),
            Event::AnswerStarted { segment, messages } => {
                self.start(record.seq, segment, messages.len(), None)?;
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
                self.start(record.seq, segment, 1, Some(covers_up_to))?;
            }
            Event::LegacyStart {
                segment,
                inputs,
                summary_for,
            } => {
                self.start(record.seq, segment, inputs.len(), summary_for)?;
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
                self.history
                    .push((f.batch.messages.into_iter().map(|m| m.text).collect(), text));
                self.last_answer = record.seq;
                self.blocked = false;
            }
            Event::Summary { text, covers_up_to } => {
                ensure!(
                    self.flight.as_ref().and_then(|f| f.batch.summary_for) == Some(covers_up_to),
                    "Summary boundary mismatch"
                );
                self.summary = Some(text);
                self.switch()?;
            }
            Event::Switched => self.switch()?,
            Event::ProviderFailed { error, .. } => {
                // Keep the exact selection for reconciliation only. Definite rejection
                // releases the selection but leaves every message in the queue.
                if !matches!(error, dialog_segment::ProviderError::DeliveryUnknown) {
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
            Event::Uncertain(_) => self.blocked = true,
            Event::Retry => self.blocked = false,
            Event::Cancel => {}
        }
        Ok(())
    }
    fn start(
        &mut self,
        start: i64,
        segment: Uuid,
        count: usize,
        summary_for: Option<i64>,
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
        self.flight = Some(Flight { start, batch });
        Ok(())
    }
    fn switch(&mut self) -> Result<()> {
        let Some((_, Request::Switch(segment))) = self.pending.pop_front() else {
            anyhow::bail!("Missing agent switch")
        };
        self.segment = Some(segment);
        self.flight = None;
        self.last_start = None;
        self.last_answer = 0;
        self.history.clear();
        self.blocked = false;
        Ok(())
    }
    pub fn has_work(&self) -> bool {
        !self.blocked && !self.pending.is_empty()
    }
    pub fn select_batch(&self) -> Option<Batch> {
        let mut inputs = Vec::new();
        let mut messages = Vec::new();
        for (seq, r) in &self.pending {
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
                        summary_for: Some(self.last_answer),
                    });
                }
                Request::Switch(_) => break,
            }
        }
        Some(Batch {
            inputs,
            messages,
            summary_for: None,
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
                dialog,
                event,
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

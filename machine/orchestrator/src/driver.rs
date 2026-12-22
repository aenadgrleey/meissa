//! Stage and reconcile one batch through the shared provider contract.
use crate::{
    policy,
    projection::{Batch, Projection},
    registry::Agent,
    store::{Entry, Event, MachineStore},
};
use anyhow::{Context, Result, bail, ensure};
use dialog_segment::{
    Checkpoint, Cursor, Event as Output, OpenSegment, OpenedSegment, Provider, ProviderError,
    SegmentContext,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
struct Attempt {
    #[serde(default)]
    revision: i64,
    native: String,
    first: Uuid,
}
#[derive(Serialize, Deserialize)]
struct Completed {
    cursor: String,
}
impl Work {
    pub fn prepare(
        store: MachineStore,
        id: Uuid,
        agent: Agent,
        provider: Arc<dyn Provider>,
        p: &Projection,
        batch: Batch,
    ) -> Result<Work> {
        let summary = p
            .summary
            .map(|id| store.journal().summary(id))
            .transpose()?;
        Ok(Work {
            cause: p.flight.as_ref().map_or(batch.cause, |f| f.id),
            history: store.projections().history(id, p)?,
            messages: if batch.summary_for.is_some() {
                vec![dialog_segment::Message::new(
                    "Summarize this dialog for the next agent. Include decisions, user intent and open questions. Omit secrets.",
                )]
            } else {
                store.journal().messages(id, &batch.inputs)?
            },
            store,
            id,
            segment: p.segment.as_ref().context("Missing segment")?.id,
            provider,
            batch,
            last_start: p.last_start,
            last_answer: p.last_answer,
            model: agent.model,
            revision: agent.revision,
            instructions: agent.instructions,
            summary,
            provider_id: agent.auth_profile_id,
            recovery: p.flight.as_ref().map(|f| f.start),
        })
    }
}

pub struct Work {
    cause: Uuid,
    provider_id: String,
    store: MachineStore,
    id: Uuid,
    segment: Uuid,
    provider: Arc<dyn Provider>,
    batch: Batch,
    instructions: String,
    model: Option<String>,
    revision: i64,
    summary: Option<String>,
    history: Vec<(Vec<String>, String)>,
    messages: Vec<dialog_segment::Message>,
    last_start: Option<i64>,
    last_answer: i64,
    recovery: Option<i64>,
}
impl Work {
    fn answer(&self, text: String, cursor: Option<Cursor>) -> Result<Entry> {
        let cursor = cursor.context("Missing answer cursor")?.as_str().to_owned();
        let (event, summary) = match self.batch.summary_for {
            Some(covers_up_to) => (Event::SummaryFinished { covers_up_to }, Some(text)),
            None => (Event::Answer { text }, None),
        };
        Ok(Entry {
            summary,
            checkpoint: Some(serde_json::to_string(&Completed { cursor })?),
            ..event.into()
        })
    }
    fn attempt(&self, start: i64) -> Result<Attempt> {
        Ok(serde_json::from_str(
            &self.store.journal().checkpoint(self.id, start)?,
        )?)
    }
    fn recover(&self, first: Uuid, mut stream: dialog_segment::EventStream) -> Result<Entry> {
        let input = stream.try_recv().context("Missing input in transcript")?;
        ensure!(
            matches!(input.event, Output::Accepted(m) if m.id == first),
            "Wrong pending input"
        );
        let reply = stream
            .try_recv()
            .context("No confirmed answer in transcript")?;
        let Output::Answer(text) = reply.event else {
            bail!("Expected answer")
        };
        ensure!(stream.is_empty(), "Unexpected later messages in transcript");
        self.answer(text, reply.cursor)
    }
    pub async fn run(mut self, cancel: CancellationToken) -> Entry {
        let result: Entry =
            match self.execute(cancel).await {
                Ok(result) => result,
                Err(_) if self.recovery.is_some() => Event::DeliveryUncertain {
                    segment: self.segment,
                }
                .into(),
                Err(e) => policy::failure(
                    self.provider_id.clone(),
                    policy::classify(e.downcast::<ProviderError>().unwrap_or_else(|_| {
                        ProviderError::Other("Could not prepare segment".into())
                    })),
                    policy::now(),
                )
                .into(),
            };
        result.caused_by(self.cause)
    }

    async fn execute(&mut self, cancel: CancellationToken) -> Result<Entry> {
        // A changed binding must not carry a native transcript, response ID
        // or old instructions across accounts. Rebuild from committed text.
        let completed = self
            .last_start
            .map(|seq| self.attempt(seq))
            .transpose()?
            .filter(|a| a.revision == self.revision);
        let cursor = if completed.is_some() {
            let saved: Completed =
                serde_json::from_str(&self.store.journal().checkpoint(self.id, self.last_answer)?)?;
            Some(Cursor::from_saved(saved.cursor))
        } else {
            None
        };
        let previous = match self.recovery {
            Some(seq) => {
                let pending = self.attempt(seq)?;
                ensure!(
                    pending.revision == self.revision,
                    "Attempt belongs to a different binding"
                );
                Some(pending)
            }
            None => completed,
        };
        let request = OpenSegment {
            segment_id: self.segment,
            checkpoint: previous.as_ref().map(|attempt| Checkpoint {
                native_id: &attempt.native,
                cursor: cursor.as_ref(),
                pending: self.recovery.is_some(),
            }),
            context: SegmentContext {
                model: self.model.as_deref(),
                instructions: &self.instructions,
                summary: self.summary.as_deref(),
                history: &self.history,
            },
        };
        let OpenedSegment {
            segment,
            events: mut stream,
        } = tokio::select! {
            result = self.provider.open(request) => result?,
            _ = cancel.cancelled(), if self.recovery.is_none() => return Ok(Event::Cancelled.into()),
        };
        if self.recovery.is_some() {
            return self.recover(previous.context("Missing pending input")?.first, stream);
        }
        ensure!(stream.is_empty(), ProviderError::DeliveryUnknown);
        let messages = std::mem::take(&mut self.messages);
        let started = match self.batch.summary_for {
            Some(covers_up_to) => Event::SummaryStarted {
                segment: self.segment,
                covers_up_to,
            },
            None => Event::AnswerStarted {
                segment: self.segment,
                messages: messages.iter().map(|m| m.id).collect(),
            },
        };
        let checkpoint = Attempt {
            revision: self.revision,
            native: segment.id(),
            first: messages[0].id,
        };
        let (_, start_id) = self.store.commit(
            self.id,
            Entry {
                checkpoint: Some(serde_json::to_string(&checkpoint)?),
                ..Entry::from(started).caused_by(self.cause)
            },
        )?;
        self.cause = start_id;
        let exec = self.store.take_exec(self.id, start_id, &messages);
        match exec {
            Some(exec) => segment.send_with_exec(messages, exec).await,
            None => segment.send(messages).await,
        }
        .map_err(|_| ProviderError::DeliveryUnknown)?;
        let mut answer = None;
        let mut cancelling = false;
        loop {
            let record = tokio::select! {
                _ = cancel.cancelled(), if !cancelling => {
                    segment.cancel().await.map_err(|_| ProviderError::DeliveryUnknown)?;
                    cancelling = true;
                    continue;
                }
                out = stream.recv() => out.ok_or(ProviderError::DeliveryUnknown)?,
            };
            match record.event {
                Output::TextDelta(delta) if self.batch.summary_for.is_none() => {
                    self.store
                        .emit_live(self.id, start_id, Event::AnswerDelta { text: delta })?;
                }
                Output::Answer(text) => {
                    answer = Some((text, record.cursor.ok_or(ProviderError::DeliveryUnknown)?));
                }
                Output::Finished => {
                    let (text, cursor) = answer.ok_or(ProviderError::DeliveryUnknown)?;
                    return self.answer(text, Some(cursor));
                }
                Output::Failed(error) => {
                    return Ok(policy::failure(
                        self.provider_id.clone(),
                        policy::classify(error),
                        policy::now(),
                    )
                    .into());
                }
                Output::Cancelled => return Ok(Event::Cancelled.into()),
                _ => {}
            }
        }
    }
}

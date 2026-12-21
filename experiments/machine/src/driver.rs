//! Stage and reconcile one batch through the shared provider contract.
use crate::{
    policy,
    projection::{Batch, Flight, Projection},
    registry::Agent,
    store::{DialogStore, Event},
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
    native: String,
    first: Uuid,
}
#[derive(Serialize, Deserialize)]
struct Completed {
    cursor: String,
}
pub struct Completion {
    pub event: Event,
    pub checkpoint: Option<String>,
}
impl From<Event> for Completion {
    fn from(event: Event) -> Self {
        Self {
            event,
            checkpoint: None,
        }
    }
}

impl Work {
    pub fn prepare(
        store: DialogStore,
        id: Uuid,
        agent: Agent,
        provider: Arc<dyn Provider>,
        p: &Projection,
        batch: Batch,
    ) -> Result<Work> {
        Ok(Work {
            store,
            id,
            segment: p.segment.as_ref().context("Missing segment")?.id,
            history: p.history.clone(),
            provider,
            batch,
            last_start: p.last_start,
            last_answer: p.last_answer,
            instructions: agent.instructions,
            summary: p.summary.clone(),
            provider_id: agent.provider,
            recovery: p.flight.clone(),
        })
    }
}

pub struct Work {
    provider_id: String,
    store: DialogStore,
    id: Uuid,
    segment: Uuid,
    provider: Arc<dyn Provider>,
    batch: Batch,
    instructions: String,
    summary: Option<String>,
    history: Vec<(Vec<String>, String)>,
    last_start: Option<i64>,
    last_answer: i64,
    recovery: Option<Flight>,
}
impl Work {
    fn answer(&self, text: String, cursor: Option<Cursor>) -> Result<Completion> {
        let cursor = cursor.context("Missing answer cursor")?.as_str().to_owned();
        let event = match self.batch.summary_for {
            Some(covers_up_to) => Event::Summary { text, covers_up_to },
            None => Event::Answer { text },
        };
        Ok(Completion {
            event,
            checkpoint: Some(serde_json::to_string(&Completed { cursor })?),
        })
    }
    fn attempt(&self, start: i64) -> Result<Attempt> {
        Ok(serde_json::from_str(
            &self.store.checkpoint(self.id, start)?,
        )?)
    }
    fn recover(&self, first: Uuid, mut stream: dialog_segment::EventStream) -> Result<Completion> {
        let input = stream.try_recv().context("Missing input in transcript")?;
        ensure!(
            matches!(input.event,Output::Accepted(m) if m.id==first),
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
    pub async fn run(self, cancel: CancellationToken) -> Completion {
        match self.execute(cancel).await {
            Ok(result) => result,
            Err(_) if self.recovery.is_some() => {
                Event::Uncertain("No confirmed result. Reconcile before sending again.".into())
                    .into()
            }
            Err(e) => policy::failure(
                self.provider_id.clone(),
                e.downcast::<ProviderError>()
                    .unwrap_or_else(|_| ProviderError::Other("Could not prepare segment".into())),
                policy::now(),
            )
            .into(),
        }
    }

    async fn execute(&self, cancel: CancellationToken) -> Result<Completion> {
        let cursor = if self.last_start.is_some() {
            let saved: Completed =
                serde_json::from_str(&self.store.checkpoint(self.id, self.last_answer)?)?;
            Some(Cursor::from_saved(saved.cursor))
        } else {
            None
        };
        let previous = self
            .recovery
            .as_ref()
            .map(|flight| flight.start)
            .or(self.last_start)
            .map(|seq| self.attempt(seq))
            .transpose()?;
        let request = OpenSegment {
            segment_id: self.segment,
            checkpoint: previous.as_ref().map(|attempt| Checkpoint {
                native_id: &attempt.native,
                cursor: cursor.as_ref(),
                pending: self.recovery.is_some(),
            }),
            context: SegmentContext {
                instructions: &self.instructions,
                summary: self.summary.as_deref(),
                history: &self.history,
            },
        };
        let OpenedSegment {
            segment,
            events: mut stream,
        } = tokio::select! {
            result=self.provider.open(request)=>result?,
            _=cancel.cancelled(), if self.recovery.is_none()=>return Ok(Event::Cancelled.into()),
        };
        if self.recovery.is_some() {
            return self.recover(previous.context("Missing pending input")?.first, stream);
        }
        ensure!(stream.is_empty(), ProviderError::DeliveryUnknown);
        let messages = self.batch.messages.clone();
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
            native: segment.id(),
            first: messages[0].id,
        };
        let dispatch =
            self.store
                .commit(self.id, started, Some(serde_json::to_string(&checkpoint)?))?;
        segment
            .send(messages)
            .await
            .map_err(|_| ProviderError::DeliveryUnknown)?;
        let mut answer = None;
        let mut cancelling = false;
        loop {
            tokio::select! {
                _=cancel.cancelled(),if !cancelling=>{segment.cancel().await.map_err(|_|ProviderError::DeliveryUnknown)?;cancelling=true;}
                out=stream.recv()=>{
                    let record=out.ok_or(ProviderError::DeliveryUnknown)?;
                    match record.event{
                        Output::TextDelta(d) if self.batch.summary_for.is_none()=>{let _=self.store.deltas.send((self.id,dispatch,d));}
                        Output::Answer(text)=>answer=Some((text,record.cursor.ok_or(ProviderError::DeliveryUnknown)?)),
                        Output::Finished=>{
                            let (text,cursor)=answer.ok_or(ProviderError::DeliveryUnknown)?;
                            return self.answer(text,Some(cursor));
                        }
                        Output::Failed(error)=>{
                            return Ok(policy::failure(self.provider_id.clone(),error,policy::now()).into());
                        }
                        Output::Cancelled=>return Ok(Event::Cancelled.into()),
                        _=>{}
                    }
                }
            }
        }
    }
}

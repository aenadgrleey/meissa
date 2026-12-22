//! Live provider tasks. A dialog stays reserved until its result has been projected.
use crate::{
    DialogId, EventId, FailureReason, RejectionReason,
    decide::DialogEffect,
    driver::Work,
    projection::Projection,
    registry::{AgentRegistry, ProviderRegistry},
    store::{Entry, Event, MachineStore},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::{sync::OwnedMutexGuard, task::JoinSet};
use tokio_util::sync::CancellationToken;

// The lock covers only the cancellation or result transaction, never provider I/O.
enum Task {
    Running(CancellationToken),
    Cancelling(EventId),
    Finished { last_seq: i64 },
}

pub(crate) struct DialogExecutor {
    store: MachineStore,
    agents: AgentRegistry,
    pub(crate) providers: ProviderRegistry,
    active: HashMap<DialogId, Arc<Mutex<Task>>>,
    jobs: JoinSet<Result<()>>,
    owner: Option<Arc<OwnedMutexGuard<()>>>,
}

impl DialogExecutor {
    pub fn new(store: MachineStore) -> Self {
        Self {
            agents: AgentRegistry::open(store.clone()),
            providers: ProviderRegistry::open(store.clone()),
            store,
            active: HashMap::new(),
            jobs: JoinSet::new(),
            owner: None,
        }
    }

    pub fn claim_dispatch(&mut self) -> Result<()> {
        self.owner = Some(Arc::new(self.store.claim_dispatch()?));
        Ok(())
    }

    /// A stale snapshot must still see a busy dialog, even if the worker has exited.
    pub fn active_at(&mut self, id: DialogId, applied: i64) -> bool {
        let Some(task) = self.active.get(&id) else {
            return false;
        };
        let projected = task.lock().is_ok_and(
            |state| matches!(*state, Task::Finished { last_seq } if last_seq <= applied),
        );
        if projected {
            self.active.remove(&id);
        }
        !projected
    }

    pub fn is_idle(&self) -> bool {
        self.active.is_empty()
    }

    // Joins propagate panics and storage failures only. Results travel via the journal.
    pub fn check_tasks(&mut self) -> Result<()> {
        while let Some(job) = self.jobs.try_join_next() {
            job??;
        }
        Ok(())
    }

    pub async fn drain(&mut self) -> Result<()> {
        while let Some(job) = self.jobs.join_next().await {
            job??;
        }
        Ok(())
    }

    fn cancel(&self, id: DialogId, command: EventId) -> Result<()> {
        let reason = if let Some(task) = self.active.get(&id) {
            let mut state = task
                .lock()
                .map_err(|_| anyhow::anyhow!("Dialog task panicked"))?;
            match &*state {
                Task::Running(token) => {
                    self.store
                        .commit(id, Entry::from(Event::CommandAccepted).caused_by(command))?;
                    token.cancel();
                    *state = Task::Cancelling(command);
                    return Ok(());
                }
                Task::Cancelling(_) => RejectionReason::AlreadyCancelling,
                Task::Finished { .. } => RejectionReason::NoActiveGeneration,
            }
        } else {
            RejectionReason::NoActiveGeneration
        };
        self.store.commit(
            id,
            Entry::from(Event::CommandRejected { reason }).caused_by(command),
        )?;
        Ok(())
    }

    fn finish(store: &MachineStore, id: DialogId, task: &Mutex<Task>, result: Entry) -> Result<()> {
        let mut state = task
            .lock()
            .map_err(|_| anyhow::anyhow!("Dialog task panicked"))?;
        let accepted = match *state {
            Task::Running(_) => None,
            Task::Cancelling(command) => Some(command),
            Task::Finished { .. } => anyhow::bail!("Duplicate task completion"),
        };
        let (last_seq, _) = store.commit_all(id, decide_completion(result, accepted))?;
        *state = Task::Finished { last_seq };
        Ok(())
    }

    pub fn execute(&mut self, id: DialogId, effect: DialogEffect, p: &Projection) -> Result<()> {
        let batch = match effect {
            DialogEffect::Stop => {
                self.store.commit(id, Event::SendStopped.into())?;
                return Ok(());
            }
            DialogEffect::Cancel(command) => return self.cancel(id, command),
            DialogEffect::FailCancel(command) => {
                self.store.commit(id, failed_cancel(command))?;
                return Ok(());
            }
            DialogEffect::Switch(command) => {
                self.store
                    .commit(id, Entry::from(Event::Switched).caused_by(command))?;
                return Ok(());
            }
            DialogEffect::Reconcile => p.flight.as_ref().context("Missing attempt")?.batch.clone(),
            DialogEffect::Summarize(command) => {
                let batch = p.summary_batch()?;
                ensure!(batch.cause == command, "Unexpected switch command");
                batch
            }
            DialogEffect::Send(ids) => p.message_batch(&ids)?,
        };
        let segment = p.segment.as_ref().context("Missing dialog")?;
        let agent = self.agents.segment(id, segment.id)?;
        let state = self
            .store
            .projections()
            .auth_profile(&agent.auth_profile_id)?;
        if state.is_none()
            || (p.flight.is_none() && state.as_ref().is_some_and(crate::store::profiles::stopped))
        {
            let event = if p.flight.is_some() {
                Event::DeliveryUncertain {
                    segment: segment.id,
                }
            } else {
                Event::SendStopped
            };
            self.store.commit(id, event.into())?;
            return Ok(());
        }
        let provider = self.providers.instance(&agent.auth_profile_id)?;
        let work = Work::prepare(self.store.clone(), id, agent, provider, p, batch)?;
        self.start(id, |cancel| work.run(cancel))
    }

    pub fn start<F>(&mut self, id: DialogId, run: impl FnOnce(CancellationToken) -> F) -> Result<()>
    where
        F: Future<Output = Entry> + Send + 'static,
    {
        ensure!(!self.active.contains_key(&id), "Overlapping dialog tasks");
        // Aborting the loop only schedules cancellation of its workers. Keep
        // dispatch exclusive until even a worker inside a commit has exited.
        let owner = self.owner.clone().context("Dispatch is not claimed")?;
        let token = CancellationToken::new();
        let task = Arc::new(Mutex::new(Task::Running(token.clone())));
        let work = run(token);
        let store = self.store.clone();
        self.active.insert(id, task.clone());
        self.jobs.spawn(async move {
            let _owner = owner;
            let result = work.await;
            Self::finish(&store, id, &task, result)
        });
        Ok(())
    }
}

fn failed_cancel(command: EventId) -> Entry {
    Entry::from(Event::CommandFailed {
        reason: FailureReason::CancellationNotConfirmed,
    })
    .caused_by(command)
}

/// Keep the original answer and its checkpoint if the provider beat a cancellation.
pub(crate) fn decide_completion(result: Entry, accepted: Option<EventId>) -> Vec<Entry> {
    match accepted {
        None => vec![result],
        Some(command) if matches!(result.event, Event::Cancelled) => {
            vec![result.caused_by(command)]
        }
        Some(command) => vec![result, failed_cancel(command)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProviderConfig, Segment};
    use uuid::Uuid;

    fn setup(store: &MachineStore) -> Result<(DialogExecutor, DialogId, EventId)> {
        let mut executor = DialogExecutor::new(store.clone());
        executor.claim_dispatch()?;
        executor
            .providers
            .add("local", ProviderConfig::OpenAi { account: None })?;
        executor.agents.add("test", "local", "")?;
        let id = DialogId::new_v4();
        let segment = Uuid::new_v4();
        let message = Uuid::new_v4();
        store.append(
            id,
            Event::Created(Segment {
                id: segment,
                agent: "test".into(),
            }),
        )?;
        store.append(id, Event::Message(message, "A".into()))?;
        let (_, start) = store.commit(
            id,
            Event::AnswerStarted {
                segment,
                messages: vec![message],
            }
            .into(),
        )?;
        Ok((executor, id, start))
    }

    fn answer(start: EventId) -> Entry {
        Entry {
            checkpoint: Some("cursor".into()),
            ..Entry::from(Event::Answer {
                text: "done".into(),
            })
            .caused_by(start)
        }
    }

    #[tokio::test]
    async fn accepted_cancel_and_duplicate_are_resolved_before_projection_catches_up() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let store = MachineStore::open(&dir.path().join("db"))?;
        let (mut executor, id, start) = setup(&store)?;
        let (finish, wait) = tokio::sync::oneshot::channel();
        executor.start(id, |token| async move {
            wait.await.unwrap();
            assert!(token.is_cancelled());
            answer(start)
        })?;
        let first = store.append(id, Event::Cancel)?;
        let second = store.append(id, Event::Cancel)?;
        let commands = store.journal().since(first - 1)?;
        let a = commands[0].envelope.id;
        let b = commands[1].envelope.id;
        executor.cancel(id, a)?;
        executor.cancel(id, b)?;
        finish.send(()).unwrap();
        executor.drain().await?;

        let log = store.journal().since(second)?;
        assert_eq!(log.len(), 4);
        assert!(matches!(log[0].envelope.event, Event::CommandAccepted));
        assert_eq!(log[0].envelope.caused_by, Some(a));
        assert!(matches!(
            log[1].envelope.event,
            Event::CommandRejected {
                reason: RejectionReason::AlreadyCancelling
            }
        ));
        assert_eq!(log[1].envelope.caused_by, Some(b));
        assert_eq!(store.journal().checkpoint(id, log[2].seq)?, "cursor");
        assert_eq!(log[2].envelope.caused_by, Some(start));
        assert!(matches!(
            log[3].envelope.event,
            Event::CommandFailed {
                reason: FailureReason::CancellationNotConfirmed
            }
        ));
        assert_eq!(log[3].envelope.caused_by, Some(a));
        assert!(executor.active_at(id, log[2].seq));
        assert!(!executor.active_at(id, log[3].seq));
        Ok(())
    }

    #[tokio::test]
    async fn completion_before_cancel_execution_rejects_the_stale_request() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = MachineStore::open(&dir.path().join("db"))?;
        let (mut executor, id, start) = setup(&store)?;
        executor.start(id, |_| async move { answer(start) })?;
        let seq = store.append(id, Event::Cancel)?;
        let command = store.journal().since(seq - 1)?[0].envelope.id;
        executor.drain().await?;
        assert!(executor.active_at(id, seq));
        executor.cancel(id, command)?;
        let log = store.journal().since(seq)?;
        assert_eq!(log.len(), 2);
        assert!(matches!(log[0].envelope.event, Event::Answer { .. }));
        assert!(matches!(
            log[1].envelope.event,
            Event::CommandRejected {
                reason: RejectionReason::NoActiveGeneration
            }
        ));
        assert_eq!(log[1].envelope.caused_by, Some(command));
        Ok(())
    }
}

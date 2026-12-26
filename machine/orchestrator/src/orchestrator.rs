use crate::{
    clock,
    decide::{Effect, decide},
    executor::DialogExecutor,
    scheduling::{Input, SchedulingState, State},
    store::MachineStore,
};
use anyhow::Result;
use tokio::time::Interval;
use tokio_util::sync::CancellationToken;

pub struct MachineOrchestrator {
    store: MachineStore,
    scheduling: SchedulingState,
    executor: DialogExecutor,
    auth: crate::auth::AuthJobs,
}

impl MachineOrchestrator {
    pub fn new(store: MachineStore) -> Self {
        Self::with_auth(store, std::sync::Arc::new(crate::LocalAuth))
    }

    pub fn with_auth(store: MachineStore, auth: std::sync::Arc<dyn crate::AuthProvider>) -> Self {
        let mut executor = DialogExecutor::new(store.clone());
        executor.providers.auth = auth.clone();
        Self {
            auth: crate::auth::AuthJobs::new(auth),
            scheduling: SchedulingState::new(&store),
            executor,
            store,
        }
    }

    pub async fn run(mut self, shutdown: CancellationToken) -> Result<()> {
        self.executor.claim_dispatch()?;
        let mut ticks = clock::ticks();
        while let Some(input) = self.next_input(&shutdown, &mut ticks).await? {
            let state = self.update(input)?;
            let now = state.now;
            let effects = decide(state);
            self.auth
                .dispatch(&self.store, self.scheduling.profiles(), now)?;
            for effect in effects {
                self.execute(effect)?;
            }
        }
        self.auth.drain().await?;
        self.executor.drain().await
    }

    async fn next_input(
        &mut self,
        shutdown: &CancellationToken,
        ticks: &mut Interval,
    ) -> Result<Option<Input>> {
        tokio::select! {
            // Drain committed records before shutdown or a time-based decision.
            biased;
            changed = self.scheduling.changed() => changed.map(|()| Some(Input::JournalChanged)),
            _ = self.store.auth.notified() => Ok(Some(Input::Tick(clock::now_ms()?))),
            _ = shutdown.cancelled(), if self.executor.is_idle() => Ok(None),
            _ = ticks.tick() => Ok(Some(Input::Tick(clock::now_ms()?))),
        }
    }

    fn update(&mut self, input: Input) -> Result<State<'_>> {
        self.executor.check_tasks()?;
        Ok(match input {
            Input::Tick(at) => self.scheduling.at(at.div_euclid(1000)),
            Input::JournalChanged => {
                let through = self.scheduling.refresh()?;
                self.executor.release(through);
                self.scheduling.open_work(|id| self.executor.is_active(id))
            }
        })
    }

    fn execute(&mut self, effect: Effect) -> Result<()> {
        match effect {
            Effect::ResumeProvider { provider, deadline } => {
                self.store.resume_if_due(provider, deadline)?;
            }
            Effect::Dialog(id, effect) => {
                self.executor
                    .execute(id, effect, self.scheduling.dialog(id)?)?
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AgentRegistry, DialogId, Event, ProviderConfig, ProviderRegistry, Segment,
        decide::DialogEffect, store::Entry,
    };
    use std::time::Duration;
    use uuid::Uuid;

    #[tokio::test(start_paused = true)]
    async fn ticks_do_not_accumulate_or_write_to_the_journal() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = MachineStore::open(&dir.path().join("dialog.db"))?;
        let mut orchestrator = MachineOrchestrator::new(store.clone());
        let shutdown = CancellationToken::new();
        let mut ticks = clock::ticks();
        let input = orchestrator
            .next_input(&shutdown, &mut ticks)
            .await?
            .unwrap();
        assert!(matches!(input, Input::JournalChanged));
        orchestrator.update(input)?;

        tokio::time::advance(Duration::from_secs(10)).await;
        let before = tokio::time::Instant::now();
        for seconds in [0, 1, 2] {
            let input = orchestrator
                .next_input(&shutdown, &mut ticks)
                .await?
                .unwrap();
            assert!(matches!(input, Input::Tick(_)));
            assert_eq!(before.elapsed(), Duration::from_secs(seconds));
            assert!(decide(orchestrator.update(input)?).is_empty());
        }
        assert_eq!(orchestrator.scheduling.applied_through(), Some(0));
        assert!(store.journal().since(0)?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn only_a_due_tick_resumes_a_provider_in_a_quiet_journal() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = MachineStore::open(&dir.path().join("dialog.db"))?;
        let mut orchestrator = MachineOrchestrator::new(store.clone());
        let shutdown = CancellationToken::new();
        let mut ticks = clock::ticks();
        ProviderRegistry::open(store.clone())
            .add("local", ProviderConfig::OpenAi { account: None })?;
        AgentRegistry::open(store.clone()).add("test", "local", "")?;
        let id = DialogId::new_v4();
        store.append(
            id,
            Event::Created(Segment {
                id: Uuid::new_v4(),
                agent: "test".into(),
            }),
        )?;
        let now = crate::policy::now();
        let failure = crate::policy::failure(
            "local".into(),
            crate::ProviderError::RateLimited {
                retry_after: Some(60),
            },
            now,
        );
        let (last_seq, _) = store.commit(id, failure.into())?;
        let input = orchestrator
            .next_input(&shutdown, &mut ticks)
            .await?
            .unwrap();
        assert!(decide(orchestrator.update(input)?).is_empty());
        let due = (now + 60) * 1000;
        assert!(decide(orchestrator.update(Input::Tick(due - 1))?).is_empty());
        let effects = decide(orchestrator.update(Input::Tick(due))?);
        assert!(
            matches!(effects.as_slice(), [Effect::ResumeProvider {provider, ..}] if provider == "local")
        );
        assert!(store.journal().since(last_seq)?.is_empty());
        for effect in effects {
            orchestrator.execute(effect)?;
        }
        let input = orchestrator
            .next_input(&shutdown, &mut ticks)
            .await?
            .unwrap();
        assert!(matches!(input, Input::JournalChanged));
        assert!(decide(orchestrator.update(input)?).is_empty());
        assert!(decide(orchestrator.update(Input::Tick(due + 1000))?).is_empty());
        assert_eq!(store.journal().since(last_seq)?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn reading_a_wake_or_selecting_a_batch_does_not_acknowledge_messages() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("dialog.db");
        let id = DialogId::new_v4();
        let segment = Uuid::new_v4();
        let first = Uuid::new_v4();
        let later = Uuid::new_v4();
        {
            let store = MachineStore::open(&path)?;
            let mut orchestrator = MachineOrchestrator::new(store.clone());
            let shutdown = CancellationToken::new();
            let mut ticks = clock::ticks();
            ProviderRegistry::open(store.clone())
                .add("local", ProviderConfig::OpenAi { account: None })?;
            AgentRegistry::open(store.clone()).add("test", "local", "")?;

            let input = orchestrator
                .next_input(&shutdown, &mut ticks)
                .await?
                .unwrap();
            orchestrator.update(input)?;
            store.append(
                id,
                Event::Created(Segment {
                    id: segment,
                    agent: "test".into(),
                }),
            )?;
            let through = store.append(id, Event::Message(first, "A".into()))?;

            // Discard one wake before applying it. The same prefix is still available.
            assert!(matches!(
                orchestrator.next_input(&shutdown, &mut ticks).await?,
                Some(Input::JournalChanged)
            ));
            let input = tokio::time::timeout(
                Duration::from_secs(1),
                orchestrator.next_input(&shutdown, &mut ticks),
            )
            .await??
            .unwrap();
            let effects = decide(orchestrator.update(input)?);
            store.append(id, Event::Message(later, "B".into()))?;
            assert!(effects.iter().any(|effect| matches!(effect,
                Effect::Dialog(dialog, DialogEffect::Send(ids)) if *dialog == id && ids == &[first])));
            assert_eq!(orchestrator.scheduling.applied_through(), Some(through));
            assert_eq!(orchestrator.scheduling.dialog(id)?.queue.len(), 1);

            // The driver persists its selection after B arrived. No answer was committed.
            store.commit(
                id,
                Entry {
                    checkpoint: Some("attempt".into()),
                    ..Event::AnswerStarted {
                        segment,
                        messages: vec![first],
                    }
                    .into()
                },
            )?;
        }

        let store = MachineStore::open(&path)?;
        let mut orchestrator = MachineOrchestrator::new(store.clone());
        let shutdown = CancellationToken::new();
        let mut ticks = clock::ticks();
        let input = orchestrator
            .next_input(&shutdown, &mut ticks)
            .await?
            .unwrap();
        let effects = decide(orchestrator.update(input)?);
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Dialog(_, DialogEffect::Reconcile)))
        );
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Dialog(_, DialogEffect::Send(_))))
        );
        assert_eq!(orchestrator.scheduling.dialog(id)?.queue.len(), 2);

        // The selection stays pending until the worker commits its result.
        let result = Entry::from(Event::Answer {
            text: "confirmed".into(),
        })
        .caused_by(orchestrator.scheduling.dialog(id)?.attempt.unwrap().id);
        // A pass reads the latest tables. A is already consumed, and B is still open.
        let before = store.append(id, Event::Retry)?;
        orchestrator.executor.claim_dispatch()?;
        orchestrator.executor.start(id, |_| async move { result })?;
        orchestrator.executor.drain().await?;
        let effects = decide(orchestrator.update(Input::JournalChanged)?);
        let committed = *store.subscribe().borrow();
        assert!(committed > before);
        assert_eq!(orchestrator.scheduling.applied_through(), Some(committed));
        assert!(orchestrator.executor.is_idle());
        assert_eq!(orchestrator.scheduling.dialog(id)?.queue.len(), 1);
        assert!(matches!(effects.as_slice(),
            [Effect::Dialog(_, DialogEffect::Send(ids))] if ids == &[later]));
        // Once B has a task, another pass must not send it again.
        orchestrator
            .executor
            .start(id, |_| std::future::pending::<Entry>())?;
        store.append(id, Event::Retry)?;
        assert!(decide(orchestrator.update(Input::JournalChanged)?).is_empty());
        Ok(())
    }
}

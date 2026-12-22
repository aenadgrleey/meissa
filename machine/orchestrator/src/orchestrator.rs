use crate::{
    DialogId, clock,
    decide::{Effect, decide},
    executor::DialogExecutor,
    projections::{Input, Projections, State},
    store::{DialogStore, Event},
};
use anyhow::Result;
use tokio::time::Interval;
use tokio_util::sync::CancellationToken;

pub struct DialogOrchestrator {
    store: DialogStore,
    projections: Projections,
    executor: DialogExecutor,
}

impl DialogOrchestrator {
    pub fn new(store: DialogStore) -> Self {
        Self {
            projections: Projections::new(store.clone()),
            executor: DialogExecutor::new(store.clone()),
            store,
        }
    }

    pub async fn run(mut self, shutdown: CancellationToken) -> Result<()> {
        self.executor.claim_dispatch()?;
        let mut ticks = clock::ticks();
        while let Some(input) = self.next_input(&shutdown, &mut ticks).await? {
            let state = self.update(input)?;
            for effect in decide(state) {
                self.execute(effect)?;
            }
        }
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
            seq = self.projections.changed() => Ok(Some(Input::JournalChanged { last_seq: seq? })),
            _ = shutdown.cancelled(), if self.executor.is_idle() => Ok(None),
            _ = ticks.tick() => Ok(Some(Input::Tick(clock::now_ms()?))),
        }
    }

    fn update(&mut self, input: Input) -> Result<State<'_>> {
        self.executor.check_tasks()?;
        self.projections
            .update(input, |id, seq| self.executor.active_at(id, seq))
    }

    fn execute(&mut self, effect: Effect) -> Result<()> {
        match effect {
            Effect::ResumeProvider(name) => {
                self.store
                    .append(DialogId::nil(), Event::ResumeProvider(name))?;
            }
            Effect::Dialog(id, effect) => {
                self.executor
                    .execute(id, effect, self.projections.dialog(id)?)?
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AgentRegistry, ProviderConfig, ProviderRegistry, Segment, decide::DialogEffect,
        store::Entry,
    };
    use std::time::Duration;
    use uuid::Uuid;

    #[tokio::test(start_paused = true)]
    async fn ticks_do_not_accumulate_or_write_to_the_journal() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = DialogStore::open(&dir.path().join("dialog.db"))?;
        let mut orchestrator = DialogOrchestrator::new(store.clone());
        let shutdown = CancellationToken::new();
        let mut ticks = clock::ticks();
        let input = orchestrator
            .next_input(&shutdown, &mut ticks)
            .await?
            .unwrap();
        assert!(matches!(input, Input::JournalChanged { last_seq: 0 }));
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
        assert_eq!(orchestrator.projections.applied_through(), Some(0));
        assert!(store.since(0)?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn only_a_due_tick_resumes_a_provider_in_a_quiet_journal() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = DialogStore::open(&dir.path().join("dialog.db"))?;
        let mut orchestrator = DialogOrchestrator::new(store.clone());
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
        assert!(matches!(effects.as_slice(), [Effect::ResumeProvider(name)] if name == "local"));
        assert!(store.since(last_seq)?.is_empty());
        for effect in effects {
            orchestrator.execute(effect)?;
        }
        let input = orchestrator
            .next_input(&shutdown, &mut ticks)
            .await?
            .unwrap();
        assert!(matches!(input, Input::JournalChanged { .. }));
        assert!(decide(orchestrator.update(input)?).is_empty());
        assert!(decide(orchestrator.update(Input::Tick(due + 1000))?).is_empty());
        assert_eq!(store.since(last_seq)?.len(), 1);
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
            let store = DialogStore::open(&path)?;
            let mut orchestrator = DialogOrchestrator::new(store.clone());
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
            assert!(
                matches!(orchestrator.next_input(&shutdown, &mut ticks).await?, Some(Input::JournalChanged { last_seq: n }) if n == through)
            );
            let input = tokio::time::timeout(
                Duration::from_secs(1),
                orchestrator.next_input(&shutdown, &mut ticks),
            )
            .await??
            .unwrap();
            store.append(id, Event::Message(later, "B".into()))?;
            let effects = decide(orchestrator.update(input)?);
            assert!(effects.iter().any(|effect| matches!(effect,
                Effect::Dialog(dialog, DialogEffect::Send(ids)) if *dialog == id && ids == &[first])));
            assert_eq!(orchestrator.projections.applied_through(), Some(through));
            assert_eq!(orchestrator.projections.dialog(id)?.pending().count(), 1);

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

        let store = DialogStore::open(&path)?;
        let mut orchestrator = DialogOrchestrator::new(store.clone());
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
        assert_eq!(orchestrator.projections.dialog(id)?.pending().count(), 2);

        // Even a finished worker does not consume A before the commit is projected.
        let result = Entry::from(Event::Answer {
            text: "confirmed".into(),
        })
        .caused_by(
            orchestrator
                .projections
                .dialog(id)?
                .flight
                .as_ref()
                .unwrap()
                .id,
        );
        // A notification captured before completion must not dispatch a second task.
        let stale = store.append(id, Event::Retry)?;
        orchestrator.executor.claim_dispatch()?;
        orchestrator.executor.start(id, |_| async move { result })?;
        orchestrator.executor.drain().await?;
        let effects = decide(orchestrator.update(Input::JournalChanged { last_seq: stale })?);
        assert!(effects.is_empty());
        assert!(!orchestrator.executor.is_idle());
        assert_eq!(orchestrator.projections.dialog(id)?.pending().count(), 2);
        let input = orchestrator
            .next_input(&shutdown, &mut ticks)
            .await?
            .unwrap();
        assert!(matches!(input, Input::JournalChanged {last_seq} if last_seq > stale));
        let effects = decide(orchestrator.update(input)?);
        assert!(orchestrator.executor.is_idle());
        assert_eq!(orchestrator.projections.dialog(id)?.pending().count(), 1);
        assert!(effects.iter().any(|effect| matches!(effect,
            Effect::Dialog(_, DialogEffect::Send(ids)) if ids == &[later])));
        Ok(())
    }
}

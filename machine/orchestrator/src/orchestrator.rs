use crate::{
    FailureReason, RejectionReason,
    driver::Work,
    policy::{self, Pauses},
    projection::Projection,
    registry::{AgentRegistry, ProviderRegistry},
    store::{DialogStore, Entry, Event},
};
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct Active {
    token: CancellationToken,
    cancel_command: Option<Uuid>,
}

pub struct DialogOrchestrator {
    store: DialogStore,
    pub(crate) agents: AgentRegistry,
    pub(crate) providers: ProviderRegistry,
}

impl DialogOrchestrator {
    pub fn new(store: DialogStore) -> Self {
        Self {
            agents: AgentRegistry::open(store.clone()),
            providers: ProviderRegistry::open(store.clone()),
            store,
        }
    }

    /// Replay the journal, drive independent dialog queues and drain on shutdown.
    pub async fn run(self, shutdown: CancellationToken) -> Result<()> {
        let _owner = self.store.claim_dispatch()?;
        let mut changes = self.store.subscribe();
        let mut dialogs = HashMap::<Uuid, Projection>::new();
        let mut active = HashMap::<Uuid, Active>::new();
        let mut jobs = JoinSet::new();
        let mut offset = 0;
        let mut draining = false;
        let mut startup = true;
        let mut pauses = Pauses::default();
        loop {
            let mut dirty = HashSet::new();
            // Process the entire observed prefix before scheduling any work. A page
            // may end on an AnswerStarted whose completion is on the next page.
            let through = *changes.borrow_and_update();
            while offset < through {
                let page = self.store.page(offset, through, 256)?;
                anyhow::ensure!(!page.is_empty(), "Missing events in the local journal");
                for record in page {
                    offset = record.seq;
                    pauses.apply(&record.envelope.event);
                    if matches!(record.envelope.event, Event::ResumeProvider(_)) {
                        // Provider changes can release multiple dialog queues.
                        dirty.extend(dialogs.keys().copied());
                        continue;
                    }
                    if matches!(
                        record.envelope.event,
                        Event::AgentConfigurationChanged { .. }
                    ) {
                        continue;
                    }
                    let id = record.envelope.dialog;
                    if matches!(record.envelope.event, Event::Cancel) {
                        // A replayed cancel must never target a new generation.
                        if !startup
                            || (record.envelope.created_at != 0
                                && !self.store.has_response(record.envelope.id)?)
                        {
                            self.cancel(id, record.envelope.id, active.get_mut(&id))?;
                        }
                        continue;
                    }
                    dialogs.entry(id).or_default().apply(record)?;
                    dirty.insert(id);
                }
            }
            if startup {
                // A detached writer may have finished after the previous snapshot.
                // Reconcile the saved input ID once. Never resubmit an in-flight batch.
                for p in dialogs.values_mut().filter(|p| p.flight.is_some()) {
                    p.blocked = false;
                }
                startup = false;
            }
            let mut wait = std::time::Duration::from_secs(86400);
            if let Some((name, deadline)) = pauses.next() {
                let seconds = deadline.saturating_sub(policy::now());
                if seconds <= 0 {
                    self.store
                        .append(Uuid::nil(), Event::ResumeProvider(name.clone()))?;
                    continue;
                }
                wait = wait.min(std::time::Duration::from_secs(seconds as u64));
            }
            for id in dirty {
                let p = &dialogs[&id];
                if active.contains_key(&id) || !p.has_work() {
                    continue;
                }
                let Some(batch) = p.select_batch() else {
                    let switch = p.first_command().context("Missing switch command")?;
                    self.store
                        .commit(id, Entry::from(Event::Switched).caused_by(switch))?;
                    continue;
                };
                let segment = p.segment.as_ref().context("Missing dialog")?;
                let agent = self.agents.get(&segment.agent)?;
                if pauses.get(&agent.provider).is_some() && p.flight.is_none() {
                    continue;
                }
                let provider = self.providers.instance(&agent.provider)?;

                let job = Work::prepare(self.store.clone(), id, agent, provider, p, batch)?;
                let cancel = CancellationToken::new();
                active.insert(
                    id,
                    Active {
                        token: cancel.clone(),
                        cancel_command: None,
                    },
                );
                jobs.spawn(async move { (id, job.run(cancel).await) });
            }
            if changes.has_changed()? {
                continue;
            }
            if draining && jobs.is_empty() {
                return Ok(());
            }
            tokio::select! {
                _ = shutdown.cancelled(), if !draining => draining = true,
                _ = tokio::time::sleep(wait) => {},
                changed = changes.changed() => changed?,
                Some(result) = jobs.join_next(), if !jobs.is_empty() => {
                    let (id, mut completion) = result?;
                    let task = active.remove(&id).context("Missing active dialog")?;
                    let cancelled = matches!(completion.event, Event::Cancelled);
                    if cancelled && task.cancel_command.is_some() {
                        completion.caused_by = task.cancel_command;
                    }
                    self.store.commit(id, completion)?;
                    if let Some(command) = task.cancel_command && !cancelled {
                        let failed = Event::CommandFailed { reason: FailureReason::CancellationNotConfirmed };
                        self.store.commit(id, Entry::from(failed).caused_by(command))?;
                    }
                }
            }
        }
    }

    fn cancel(&self, dialog: Uuid, command: Uuid, active: Option<&mut Active>) -> Result<()> {
        let response = match active {
            None => Event::CommandRejected {
                reason: RejectionReason::NoActiveGeneration,
            },
            Some(task) if task.cancel_command.is_some() => Event::CommandRejected {
                reason: RejectionReason::AlreadyCancelling,
            },
            Some(task) => {
                self.store.commit(
                    dialog,
                    Entry::from(Event::CommandAccepted).caused_by(command),
                )?;
                task.cancel_command = Some(command);
                task.token.cancel();
                return Ok(());
            }
        };
        self.store
            .commit(dialog, Entry::from(response).caused_by(command))?;
        Ok(())
    }
}

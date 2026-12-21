use crate::{
    driver::Work,
    policy::{self, Pauses},
    projection::Projection,
    registry::{AgentRegistry, ProviderRegistry},
    store::{DialogStore, Event},
};
use anyhow::{Context, Result};

use std::collections::{HashMap, HashSet};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub struct DialogOrchestrator {
    pub store: DialogStore,
    pub agents: AgentRegistry,
    pub providers: ProviderRegistry,
}

impl DialogOrchestrator {
    pub async fn run(self, shutdown: CancellationToken) -> Result<()> {
        let mut changes = self.store.subscribe();
        let mut dialogs = HashMap::<Uuid, Projection>::new();
        let mut active = HashMap::<Uuid, CancellationToken>::new();
        let mut jobs = JoinSet::new();
        let mut offset = 0;
        let mut draining = false;
        let mut startup = true;
        let mut pauses = Pauses::default();
        loop {
            let mut dirty = HashSet::new();
            changes.borrow_and_update();
            for record in self.store.since(offset)? {
                offset = record.seq;
                pauses.apply(&record.event);
                if matches!(record.event, Event::ResumeProvider(_)) {
                    // Provider changes can release multiple dialog queues.
                    dirty.extend(dialogs.keys().copied());
                    continue;
                }
                let id = record.dialog;
                if matches!(record.event, Event::Cancel)
                    && let Some(cancel) = active.get(&id)
                {
                    cancel.cancel();
                }
                dialogs.entry(id).or_default().apply(record)?;
                dirty.insert(id);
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
                    self.store.append(id, Event::Switched)?;
                    continue;
                };
                let segment = p.segment.as_ref().context("Missing dialog")?;
                let agent = self.agents.get(&segment.agent)?;
                if pauses.0.contains_key(&agent.provider) && p.flight.is_none() {
                    continue;
                }
                let provider = self.providers.instance(&agent.provider)?;

                let job = Work::prepare(self.store.clone(), id, agent, provider, p, batch)?;
                let cancel = CancellationToken::new();
                active.insert(id, cancel.clone());
                jobs.spawn(async move { (id, job.run(cancel).await) });
            }
            if changes.has_changed()? {
                continue;
            }
            if draining && jobs.is_empty() {
                return Ok(());
            }
            tokio::select! {
                _=shutdown.cancelled(),if !draining=>draining=true,
                _=tokio::time::sleep(wait)=>{},
                changed=changes.changed()=>changed?,
                Some(result)=jobs.join_next(),if !jobs.is_empty()=>{
                    let (id,completion)=result?;
                    self.store.commit(id,completion.event,completion.checkpoint)?;
                    active.remove(&id);
                }
            }
        }
    }
}

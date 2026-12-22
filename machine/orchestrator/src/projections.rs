//! The Machine's local projections and the state observed on a single pass.
use crate::{
    DialogId, Envelope, EventId, ProviderAvailability, Timestamp,
    projection::Projection,
    registry::AgentRegistry,
    store::{DialogStore, Event},
};
use anyhow::{Context, Result, ensure};
use std::collections::{HashMap, HashSet};
use tokio::sync::watch;

pub(crate) enum Input {
    JournalChanged { last_seq: i64 },
    Tick(Timestamp),
}

pub(crate) struct State<'a> {
    pub dialogs: Vec<ChangedDialog<'a>>,
    pub deadline: Option<(&'a str, i64)>,
    pub now: i64,
}

/// Facts at one scheduling pass. A task may be active before its start is recorded.
#[derive(Default)]
pub(crate) struct DialogState<'a> {
    pub pending_cancels: &'a [EventId],
    pub accepted_cancel: Option<EventId>,
    pub active: bool,
    pub blocked: bool,
    pub unfinished: bool,
    pub startup: bool,
    pub has_answer: bool,
    pub provider_paused: bool,
}

pub(crate) struct ChangedDialog<'a> {
    pub id: DialogId,
    pub state: DialogState<'a>,
    projection: &'a Projection,
}

impl ChangedDialog<'_> {
    pub fn pending(&self) -> impl Iterator<Item = &Envelope> {
        self.projection.pending()
    }
}

pub(crate) struct Projections {
    store: DialogStore,
    agents: AgentRegistry,
    dialogs: HashMap<DialogId, Projection>,
    availability: ProviderAvailability,
    changes: watch::Receiver<i64>,
    applied: Option<i64>,
}

impl Projections {
    pub fn new(store: DialogStore) -> Self {
        Self {
            changes: store.subscribe(),
            agents: AgentRegistry::open(store.clone()),
            store,
            dialogs: HashMap::new(),
            availability: ProviderAvailability::default(),
            applied: None,
        }
    }

    /// Wait on the applied position. Dropping a notification consumes no records.
    pub async fn changed(&mut self) -> Result<i64> {
        match self.applied {
            None => Ok(*self.changes.borrow()),
            Some(applied) => Ok(*self.changes.wait_for(|seq| *seq > applied).await?),
        }
    }

    #[cfg(test)]
    pub fn applied_through(&self) -> Option<i64> {
        self.applied
    }

    pub fn dialog(&self, id: DialogId) -> Result<&Projection> {
        self.dialogs.get(&id).context("Missing dialog projection")
    }

    pub fn update(
        &mut self,
        input: Input,
        mut active_at: impl FnMut(DialogId, i64) -> bool,
    ) -> Result<State<'_>> {
        match input {
            Input::Tick(at) => Ok(State {
                dialogs: Vec::new(),
                deadline: self.availability.next(),
                now: at.div_euclid(1000),
            }),
            Input::JournalChanged { last_seq } => {
                let startup = self.applied.is_none();
                let dirty = self.catch_up(last_seq)?;
                let paused = self.paused_agents()?;
                let dialogs = dirty
                    .into_iter()
                    .map(|id| {
                        let projection = &self.dialogs[&id];
                        let state = DialogState {
                            startup,
                            active: active_at(id, last_seq),
                            blocked: projection.blocked,
                            unfinished: projection.flight.is_some(),
                            has_answer: projection.last_answer_id.is_some(),
                            pending_cancels: &projection.pending_cancels,
                            accepted_cancel: projection.accepted_cancel,
                            provider_paused: projection
                                .segment
                                .as_ref()
                                .is_some_and(|s| paused.contains(&s.agent)),
                        };
                        ChangedDialog {
                            id,
                            state,
                            projection,
                        }
                    })
                    .collect();
                // A replay cursor only tracks projection progress. It says nothing
                // about completion of any command in this prefix.
                self.applied = Some(last_seq);
                Ok(State {
                    dialogs,
                    deadline: self.availability.next(),
                    now: crate::policy::now(),
                })
            }
        }
    }

    fn catch_up(&mut self, through: i64) -> Result<HashSet<DialogId>> {
        let mut dirty = HashSet::new();
        // A start and its completion may be on different pages. Decide only
        // after applying the entire observed prefix, including our own writes.
        let mut offset = self.applied.unwrap_or_default();
        while offset < through {
            let page = self.store.page(offset, through, 256)?;
            ensure!(!page.is_empty(), "Missing events in the local journal");
            for record in page {
                offset = record.seq;
                self.availability.apply(&record.envelope.event);
                match &record.envelope.event {
                    Event::ResumeProvider(_) => dirty.extend(self.dialogs.keys().copied()),
                    Event::AgentConfigurationChanged { .. } => {}
                    _ => {
                        let id = record.envelope.dialog;
                        let projection = self.dialogs.entry(id).or_default();
                        if matches!(record.envelope.event, Event::Created(_)) {
                            let history = self
                                .store
                                .initial_context(id)?
                                .into_iter()
                                .map(|(user, assistant)| (vec![user], assistant))
                                .collect();
                            projection.history = std::sync::Arc::new(history);
                        }
                        projection.apply(record)?;
                        dirty.insert(id);
                    }
                }
            }
        }
        Ok(dirty)
    }

    fn paused_agents(&self) -> Result<HashSet<String>> {
        if self.availability.is_empty() {
            return Ok(HashSet::new());
        }
        Ok(self
            .agents
            .list()?
            .into_iter()
            .filter_map(|(agent, provider)| self.availability.get(&provider).map(|_| agent))
            .collect())
    }
}

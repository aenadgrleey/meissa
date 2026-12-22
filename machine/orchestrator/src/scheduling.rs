//! Process-local scheduling state. SQLite reads finish before we inspect live tasks.
use crate::{
    DialogId, EventId, Timestamp,
    projection::{Pending, Projection},
    store::{MachineStore, ProjectionStore, Snapshot},
};
use anyhow::{Context, Result};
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
    pub send_stopped: bool,
}

pub(crate) struct ChangedDialog<'a> {
    pub id: DialogId,
    pub state: DialogState<'a>,
    projection: &'a Projection,
}

impl ChangedDialog<'_> {
    pub fn pending(&self) -> impl Iterator<Item = &Pending> {
        self.projection.pending()
    }
}

pub(crate) struct SchedulingState {
    store: ProjectionStore,
    page: Snapshot,
    changes: watch::Receiver<i64>,
}

impl SchedulingState {
    pub fn new(store: &MachineStore) -> Self {
        Self {
            changes: store.subscribe(),
            store: store.projections().clone(),
            page: Snapshot::default(),
        }
    }

    /// Wait on the applied position. Dropping a notification consumes no records.
    pub async fn changed(&mut self) -> Result<i64> {
        if let Some(through) = self.page.cursor.pending_page() {
            return Ok(through);
        }
        match self.page.cursor.applied {
            None => Ok(*self.changes.borrow()),
            Some(applied) => Ok(*self.changes.wait_for(|seq| *seq > applied).await?),
        }
    }

    #[cfg(test)]
    pub fn applied_through(&self) -> Option<i64> {
        self.page.cursor.applied
    }

    pub fn profiles(&self) -> &[crate::AuthProfileState] {
        &self.page.profiles
    }

    pub fn dialog(&self, id: DialogId) -> Result<&Projection> {
        self.page
            .dialogs
            .get(&id)
            .context("Missing dialog projection")
    }

    pub fn update(
        &mut self,
        input: Input,
        mut active_at: impl FnMut(DialogId, i64) -> bool,
    ) -> Result<State<'_>> {
        match input {
            Input::Tick(at) => Ok(State {
                dialogs: Vec::new(),
                deadline: self.page.availability.next(),
                now: at.div_euclid(1000),
            }),
            Input::JournalChanged { last_seq } => {
                let startup = self.page.cursor.applied.is_none();
                // A wake is a lower bound. The database may already include a
                // completion or another command when we acquire the read lock.
                self.page = self.store.snapshot(last_seq, &self.page.cursor)?;
                let dialogs = self
                    .page
                    .changed
                    .iter()
                    .copied()
                    .filter_map(|id| {
                        // Never acquire a task lock while holding the database lock.
                        let active = active_at(id, self.page.through);
                        let projection = self.page.dialogs.get(&id)?;
                        let state = DialogState {
                            startup,
                            active,
                            blocked: projection.blocked,
                            unfinished: projection.flight.is_some(),
                            has_answer: projection.last_answer_id.is_some(),
                            pending_cancels: &projection.pending_cancels,
                            accepted_cancel: projection.accepted_cancel,
                            provider_paused: self.page.paused.contains(&id),
                            send_stopped: projection.stop_pending
                                || self.page.stopped.contains(&id),
                        };
                        Some(ChangedDialog {
                            id,
                            state,
                            projection,
                        })
                    })
                    .collect();
                Ok(State {
                    dialogs,
                    deadline: self.page.availability.next(),
                    now: crate::policy::now(),
                })
            }
        }
    }
}

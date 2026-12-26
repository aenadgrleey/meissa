//! What the scheduler knows: the open work in the tables and the current time.
//! Every pass reads all open work again, so a missed wake loses nothing.
use crate::{
    DialogId, Timestamp,
    dialog::Dialog,
    store::{MachineStore, ProjectionStore, Snapshot},
};
use anyhow::{Context, Result};
use tokio::sync::watch;

pub(crate) enum Input {
    JournalChanged,
    Tick(Timestamp),
}

pub(crate) struct State<'a> {
    pub dialogs: Vec<OpenDialog<'a>>,
    pub deadline: Option<(&'a str, i64)>,
    pub now: i64,
}

pub(crate) struct OpenDialog<'a> {
    pub id: DialogId,
    pub dialog: &'a Dialog,
    /// A task may be active before its start is recorded.
    pub active: bool,
    /// The first pass after Machine opens.
    pub startup: bool,
}

pub(crate) struct SchedulingState {
    store: ProjectionStore,
    changes: watch::Receiver<i64>,
    applied: Option<i64>,
    startup: bool,
    snapshot: Snapshot,
}

impl SchedulingState {
    pub fn new(store: &MachineStore) -> Self {
        Self {
            changes: store.subscribe(),
            store: store.projections().clone(),
            applied: None,
            startup: true,
            snapshot: Snapshot::default(),
        }
    }

    /// Dropping this wait consumes nothing: only a pass moves the position.
    pub async fn changed(&mut self) -> Result<()> {
        if let Some(applied) = self.applied {
            self.changes.wait_for(|seq| *seq > applied).await?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn applied_through(&self) -> Option<i64> {
        self.applied
    }

    pub fn profiles(&self) -> &[crate::AuthProfileState] {
        &self.snapshot.profiles
    }

    pub fn dialog(&self, id: DialogId) -> Result<&Dialog> {
        self.snapshot
            .dialogs
            .iter()
            .find_map(|(open, dialog)| (*open == id).then_some(dialog))
            .context("Dialog has no open work")
    }

    /// Read all open work. Return the journal position it reflects.
    pub fn refresh(&mut self) -> Result<i64> {
        self.snapshot = self.store.snapshot()?;
        self.startup = self.applied.is_none();
        self.applied = Some(self.snapshot.through);
        Ok(self.snapshot.through)
    }

    pub fn open_work(&self, is_active: impl Fn(DialogId) -> bool) -> State<'_> {
        let dialogs = self.snapshot.dialogs.iter().map(|(id, dialog)| OpenDialog {
            id: *id,
            dialog,
            active: is_active(*id),
            startup: self.startup,
        });
        State {
            dialogs: dialogs.collect(),
            ..self.at(crate::policy::now())
        }
    }

    /// A clock tick only checks provider deadlines.
    pub fn at(&self, now: i64) -> State<'_> {
        State {
            dialogs: Vec::new(),
            deadline: self.snapshot.availability.next(),
            now,
        }
    }
}

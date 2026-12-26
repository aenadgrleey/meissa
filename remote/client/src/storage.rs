//! What a screen shows. Reading never fails because of the network.
use crate::{
    Live,
    worker::{Handle, State},
};
use anyhow::Result;
use dialog_events::{DialogId, Segment, rows::MessageRow};
use meissa_core::{AgentSettings, ProviderInfo};

/// Ask for the whole dialog. It loads in pages.
pub const ALL: u32 = u32::MAX;

#[derive(Clone, Debug, PartialEq)]
pub struct Rows<T> {
    pub rows: Vec<T>,
    /// Everything you asked for is here. If not, the rest is loading, or it
    /// waits for a connection.
    pub is_complete: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Dialog {
    pub id: DialogId,
    pub segment: Segment,
    /// Of the active segment.
    pub settings: AgentSettings,
    /// An answer or a summary is on its way.
    pub working: bool,
    /// Nothing runs until `Actor::retry`.
    pub blocked: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Agent {
    pub name: String,
    pub settings: AgentSettings,
}

#[derive(Clone)]
pub struct Storage(pub(crate) Handle);

impl Storage {
    /// Oldest first.
    pub fn dialogs(&self) -> Live<Rows<Dialog>> {
        Live::new(&self.0, dialogs)
    }

    /// The newest `last` rows of a dialog and everything that comes after them,
    /// in reading order. Nothing is missing between them. To scroll up, ask for
    /// more: what is already here is not loaded again.
    ///
    /// Fewer complete rows than `last` mean that the dialog starts here. An
    /// answer that is being written is an ordinary row with a growing text.
    pub fn messages(&self, dialog: DialogId, last: u32) -> Live<Rows<MessageRow>> {
        Live::new(&self.0, move |state| messages(state, dialog, last)).window(dialog, last)
    }

    pub fn agents(&self) -> Live<Rows<Agent>> {
        Live::new(&self.0, |state| {
            let known = state.directory.iter().flat_map(|d| &d.agent_settings);
            Ok(Rows {
                rows: known
                    .map(|(name, settings)| Agent {
                        name: name.clone(),
                        settings: settings.clone(),
                    })
                    .collect(),
                is_complete: state.directory.is_some(),
            })
        })
    }

    /// Accounts and API keys the agents run on. Credentials stay on Machine.
    pub fn profiles(&self) -> Live<Rows<ProviderInfo>> {
        Live::new(&self.0, |state| {
            let known = state.directory.iter().flat_map(|d| &d.providers);
            Ok(Rows {
                rows: known.cloned().collect(),
                is_complete: state.directory.is_some(),
            })
        })
    }
}

fn dialogs(state: &State) -> Result<Rows<Dialog>> {
    let settings = state.directory.as_ref().map(|d| &d.segment_settings);
    let rows = state.store.dialogs()?.into_iter();
    Ok(Rows {
        rows: rows
            .map(|row| Dialog {
                settings: settings
                    .and_then(|s| s.get(&row.id))
                    .cloned()
                    .unwrap_or_default(),
                id: row.id,
                segment: row.segment,
                working: row.attempt.is_some() && !row.blocked,
                blocked: row.blocked,
            })
            .collect(),
        // Machine always sends the whole list.
        is_complete: state.directory.is_some(),
    })
}

fn messages(state: &State, dialog: DialogId, last: u32) -> Result<Rows<MessageRow>> {
    let newest = state.store.newest(dialog, last)?;
    let mut rows = newest.rows;
    let is_complete = newest.start || rows.len() >= last as usize;
    if let Some(draft) = state.draft(dialog) {
        let at = rows.partition_point(|row| row.key < draft.key);
        rows.insert(at, draft);
        if rows.len() > last as usize {
            rows.remove(0);
        }
    }
    Ok(Rows { rows, is_complete })
}

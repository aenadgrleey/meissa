//! What a screen shows. Reading never fails because of the network.
use crate::worker::{Handle, State};
use anyhow::Result;
use dialog_events::{DialogId, rows::Message};

/// Ask for the whole dialog. It loads in pages.
pub const ALL: u32 = u32::MAX;

#[derive(Clone, Debug, PartialEq)]
pub struct Rows<T> {
    pub rows: Vec<T>,
    /// Everything you asked for is here. If not, the rest is loading, or it
    /// waits for a connection.
    pub is_complete: bool,
}

/// Has a method for every table and view of `schema/meissa.yaml`.
#[derive(Clone)]
pub struct Storage(pub(crate) Handle);

/// Fewer complete rows than `last` mean that the dialog starts here.
pub(crate) fn messages(state: &State, dialog: DialogId, last: u32) -> Result<Rows<Message>> {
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

use super::Reply;
use anyhow::Result;
use dialog_events::{
    DialogId, EventId,
    rows::{Batch, Body, Draft, MessageRow, Status, WAITING},
};
use meissa_remote_store::{Piece, Store};
use std::collections::HashMap;

/// What a view has to show. Rows come finished from Machine.
#[derive(Debug)]
pub enum Change {
    Selected(DialogId),
    Directory(super::Directory),
    Reply(Reply),
    /// The next piece of an answer that is being written.
    Draft {
        dialog: DialogId,
        text: String,
    },
    Answer {
        dialog: DialogId,
        text: String,
        /// The part already shown as a draft.
        previous: String,
    },
    /// A notice, or an agent switch that has started or finished.
    Row {
        dialog: DialogId,
        row: MessageRow,
    },
    History(Vec<Piece>),
    Error(String),
}

/// This window: its selection, its copy of the rows and unfinished answers.
pub struct State {
    pub selected: Option<DialogId>,
    pub(super) store: Store,
    drafts: HashMap<DialogId, (EventId, String)>,
}

impl State {
    pub fn new(store: Store) -> Self {
        Self {
            selected: None,
            store,
            drafts: HashMap::new(),
        }
    }

    pub fn draft(&self, id: DialogId) -> Option<&str> {
        self.drafts.get(&id).map(|(_, text)| text.as_str())
    }

    /// Save the rows and pick out what is new. Opening a dialog or scrolling
    /// back also brings rows, and those are not news.
    pub(super) fn apply(&mut self, batch: Batch) -> Result<Vec<Change>> {
        let mut since = HashMap::new();
        for feed in &batch.feeds {
            if self.store.is_live(feed.dialog)
                && let Some(held) = self.store.held(feed.dialog)?
            {
                since.insert(feed.dialog, held.version);
            }
        }
        self.store.apply(&batch)?;
        let mut changes = Vec::new();
        for feed in batch.feeds {
            let dialog = feed.dialog;
            let Some(since) = since.get(&dialog) else {
                continue;
            };
            for row in feed.rows {
                if !(since + 1..WAITING).contains(&row.key.place) {
                    continue;
                }
                changes.push(match row.body {
                    Body::Message(_) => continue,
                    Body::Answer(text) => Change::Answer {
                        dialog,
                        text,
                        previous: self.drafts.remove(&dialog).map(|d| d.1).unwrap_or_default(),
                    },
                    Body::Agent(_) | Body::Notice(_) => Change::Row { dialog, row },
                });
            }
        }
        let ended: Vec<_> = self.drafts.iter().map(|(id, d)| (*id, d.0)).collect();
        for (dialog, attempt) in ended {
            if !self.writing(dialog, attempt)? {
                self.drafts.remove(&dialog);
            }
        }
        Ok(changes)
    }

    /// A late piece must never attach itself to another answer.
    pub(super) fn extend(&mut self, draft: Draft) -> Result<Option<Change>> {
        let Draft {
            dialog,
            attempt,
            at,
            text,
        } = draft;
        if !self.writing(dialog, attempt)? {
            return Ok(None);
        }
        let saved = self
            .drafts
            .entry(dialog)
            .or_insert_with(|| (attempt, String::new()));
        if saved.0 != attempt || at == 0 {
            *saved = (attempt, String::new());
        }
        // Never show text with a gap. The finished answer comes as a row anyway.
        if saved.1.len() != at {
            return Ok(None);
        }
        saved.1.push_str(&text);
        Ok(Some(Change::Draft { dialog, text }))
    }

    fn writing(&self, dialog: DialogId, attempt: EventId) -> Result<bool> {
        let row = self.store.dialog(dialog)?;
        Ok(row.is_some_and(|row| row.attempt == Some(attempt) && !row.blocked))
    }
}

/// A switch that has not happened yet is not part of the history.
pub fn happened(row: &MessageRow) -> bool {
    !matches!(row.body, Body::Agent(_)) || row.status == Status::Done
}

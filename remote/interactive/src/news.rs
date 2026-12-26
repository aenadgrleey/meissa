//! A terminal cannot repaint what it has printed. This finds what to add to it.
use meissa_client::{
    Agent, AgentSettings, Body, Connection, Dialog, DialogId, MessageRow, ProviderInfo, Rows,
    Status, WAITING,
};
use uuid::Uuid;

/// What a view has to show.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Selected(DialogId),
    ProfileAdded(String),
    AgentAdded(String),
    Queued(Uuid),
    SwitchQueued,
    Done,
    List {
        dialogs: Vec<(Dialog, AgentSettings)>,
        agents: Vec<Agent>,
        profiles: Vec<ProviderInfo>,
    },
    /// All profiles after one of them changed. The first list is for reference.
    Profiles {
        list: Vec<ProviderInfo>,
        first: bool,
    },
    Connection(Connection),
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
    History(Rows<MessageRow>),
    Error(String),
}

/// A switch that has not happened yet is not part of the history.
pub fn happened(row: &MessageRow) -> bool {
    !matches!(row.body, Body::Agent(_)) || row.status == Status::Done
}

fn draft(rows: &[MessageRow]) -> Option<(&MessageRow, &str)> {
    rows.iter().find_map(|row| match &row.body {
        Body::Answer(text) if row.status == Status::Working => Some((row, text.as_str())),
        _ => None,
    })
}

fn placed(rows: &[MessageRow]) -> impl Iterator<Item = &MessageRow> {
    let unfinished = draft(rows).map(|(row, _)| row.key);
    rows.iter()
        .filter(move |row| row.key.place < WAITING && Some(row.key) != unfinished)
}

/// Rows take their place in the order things happen. So everything after the
/// last known place is new, and rows loaded above it are not.
pub fn news(dialog: DialogId, shown: &[MessageRow], next: &[MessageRow]) -> Vec<Change> {
    let known = placed(shown).map(|row| row.key.place).max().unwrap_or(0);
    let mut written = draft(shown).map(|(row, text)| (row.id, text));
    let mut changes = Vec::new();
    for row in placed(next).filter(|row| row.key.place > known) {
        changes.push(match &row.body {
            Body::Message(_) => continue,
            Body::Answer(text) => Change::Answer {
                dialog,
                text: text.clone(),
                previous: written
                    .take_if(|(id, _)| *id == row.id)
                    .map(|(_, text)| text.to_owned())
                    .unwrap_or_default(),
            },
            Body::Agent(_) | Body::Notice(_) => Change::Row {
                dialog,
                row: row.clone(),
            },
        });
    }
    if let Some((row, text)) = draft(next) {
        let before = written
            .filter(|(id, _)| *id == row.id)
            .map(|(_, text)| text);
        // After a lost connection the text may start over.
        let added = before.and_then(|b| text.strip_prefix(b)).unwrap_or(text);
        if !added.is_empty() {
            changes.push(Change::Draft {
                dialog,
                text: added.to_owned(),
            });
        }
    }
    changes
}

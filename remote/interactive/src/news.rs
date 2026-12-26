//! A terminal cannot repaint what it has printed. This finds what to add to it.
use meissa_client::{
    Agent, Connection, Dialog, DialogId, DialogSettings, Message, MessageKind, MessageStatus,
    Profile, Rows, WAITING,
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
        dialogs: Vec<Dialog>,
        settings: Vec<DialogSettings>,
        agents: Vec<Agent>,
        profiles: Vec<Profile>,
    },
    /// All profiles after one of them changed. The first list is for reference.
    Profiles {
        list: Vec<Profile>,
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
        row: Message,
    },
    History(Rows<Message>),
    Error(String),
}

/// A switch that has not happened yet is not part of the history.
pub fn happened(row: &Message) -> bool {
    row.kind != MessageKind::Switch || row.status == MessageStatus::Done
}

fn draft(rows: &[Message]) -> Option<(&Message, &str)> {
    let row = rows
        .iter()
        .find(|row| row.kind == MessageKind::Answer && row.status == MessageStatus::Working)?;
    Some((row, row.text.as_deref()?))
}

fn placed(rows: &[Message]) -> impl Iterator<Item = &Message> {
    let unfinished = draft(rows).map(|(row, _)| row.key);
    rows.iter()
        .filter(move |row| row.key.place < WAITING && Some(row.key) != unfinished)
}

/// Rows take their place in the order things happen. So everything after the
/// last known place is new, and rows loaded above it are not.
pub fn news(dialog: DialogId, shown: &[Message], next: &[Message]) -> Vec<Change> {
    let known = placed(shown).map(|row| row.key.place).max().unwrap_or(0);
    let mut written = draft(shown).map(|(row, text)| (row.id, text));
    let mut changes = Vec::new();
    for row in placed(next).filter(|row| row.key.place > known) {
        changes.push(match row.kind {
            MessageKind::Message => continue,
            MessageKind::Answer => Change::Answer {
                dialog,
                text: row.text.clone().unwrap_or_default(),
                previous: written
                    .take_if(|(id, _)| *id == row.id)
                    .map(|(_, text)| text.to_owned())
                    .unwrap_or_default(),
            },
            MessageKind::Switch | MessageKind::Notice => Change::Row {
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

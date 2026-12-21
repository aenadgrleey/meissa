use crate::{
    intents::{Action, Catalog},
    state::UiState,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tokio::sync::watch;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub row: u16,
    pub col: u16,
    pub text: String,
}

pub type Elements = BTreeMap<String, Item>;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Screen {
    pub rev: u64,
    pub elements: Elements,
    pub intents: Catalog,
}

#[derive(Clone, Default)]
pub struct Frame {
    pub screen: Screen,
    pub state: UiState,
}

#[derive(Debug, Clone, Serialize)]
pub struct Change {
    #[serde(rename = "-", skip_serializing_if = "Option::is_none")]
    pub before: Option<Item>,
    #[serde(rename = "+", skip_serializing_if = "Option::is_none")]
    pub after: Option<Item>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Screen(Screen),
    Diff {
        from: u64,
        rev: u64,
        changes: BTreeMap<String, Change>,
        intents: Catalog,
    },
    UiState {
        rev: u64,
        state: UiState,
        intents: Catalog,
    },
    Error {
        rev: u64,
        reason: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    GetScreen {},
    GetUiState {},
    Dispatch(Action),
}

fn diff(old: &Screen, new: &Screen) -> Message {
    let mut changes = BTreeMap::new();
    for (id, item) in &old.elements {
        let next = new.elements.get(id);
        if next != Some(item) {
            changes.insert(
                id.clone(),
                Change {
                    before: Some(item.clone()),
                    after: next.cloned(),
                },
            );
        }
    }
    for (id, item) in &new.elements {
        if !old.elements.contains_key(id) {
            changes.insert(
                id.clone(),
                Change {
                    before: None,
                    after: Some(item.clone()),
                },
            );
        }
    }
    Message::Diff {
        from: old.rev,
        rev: new.rev,
        intents: new.intents.clone(),
        changes,
    }
}

// Each subscriber has its own base. Reading UI state never acknowledges a screen.
pub struct Session {
    frames: watch::Receiver<Frame>,
    last: Option<Screen>,
}

impl Session {
    pub fn new(mut frames: watch::Receiver<Frame>) -> Self {
        frames.mark_changed();
        Self { frames, last: None }
    }

    pub fn pending(&self) -> bool {
        self.frames.has_changed().unwrap_or(false)
    }

    pub async fn changed(&mut self) -> Result<(), watch::error::RecvError> {
        self.frames.changed().await
    }

    pub fn update(&mut self) -> Message {
        let next = self.frames.borrow_and_update().screen.clone();
        let message = match &self.last {
            Some(old) => diff(old, &next),
            None => Message::Screen(next.clone()),
        };
        self.last = Some(next);
        message
    }

    pub fn get_screen(&mut self) -> Message {
        self.last = None;
        self.update()
    }

    pub fn get_ui_state(&self) -> Message {
        let f = self.frames.borrow();
        Message::UiState {
            rev: f.screen.rev,
            state: f.state,
            intents: f.screen.intents.clone(),
        }
    }

    pub fn error(&self, reason: String) -> Message {
        Message::Error {
            rev: self.frames.borrow().screen.rev,
            reason,
        }
    }
}

impl Screen {
    // Verify the base and all old values before applying anything.
    pub fn apply(&mut self, message: Message) -> bool {
        match message {
            Message::Screen(screen) => *self = screen,
            Message::Diff {
                from,
                rev,
                changes,
                intents,
            } => {
                if self.rev != from
                    || rev <= from
                    || changes
                        .iter()
                        .any(|(k, v)| self.elements.get(k) != v.before.as_ref())
                {
                    return false;
                }
                for (id, change) in changes {
                    if let Some(item) = change.after {
                        self.elements.insert(id, item);
                    } else {
                        self.elements.remove(&id);
                    }
                }
                self.intents = intents;
                self.rev = rev;
            }
            _ => return false,
        }
        true
    }
}

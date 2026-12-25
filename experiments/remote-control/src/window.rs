//! A fake chat window. It shows its state and applies simple actions. It never waits for
//! anyone. Work with several steps, such as a translation, is a program outside the window.
use crate::{Action as Described, CallError, Code, NoArgs, catalog_of, split};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// What others may ask of this window. Buttons, the CLI and programs use the same list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "method",
    content = "args",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum Action {
    /// Replace the draft. `rev` is the revision you read
    SetDraft { text: String, rev: u64 },
    /// Show or hide the keyboard
    ToggleKeyboard {},
    /// Show or hide the sidebar
    ToggleSidebar {},
}

/// What others may see.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Shared {
    pub draft: Draft,
    /// Null when this window has none.
    pub keyboard: Option<bool>,
    pub sidebar: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Draft {
    pub text: String,
    pub rev: u64,
}

/// Everything that can happen to the window. Only `Action` can come from outside.
pub enum Event {
    Action(Action),
    Typed(String),
    /// Stands in for a panel or mini-app appearing and disappearing.
    Available {
        method: String,
        on: bool,
    },
}

#[derive(Clone)]
pub struct State {
    shared: Shared,
    off: BTreeSet<String>,
}

/// The only code that changes a window, whoever asked. An error changes nothing.
pub fn reduce(state: &State, event: Event) -> Result<State, CallError> {
    let mut next = state.clone();
    let shared = &mut next.shared;
    match event {
        Event::Typed(text) => shared.draft.write(text),
        Event::Available { method, on: true } => _ = next.off.remove(&method),
        Event::Available { method, on: false } => _ = next.off.insert(method),
        Event::Action(action) => {
            let (method, _) = split(&action);
            if !state.allows(&method) {
                return Err(unknown(&method));
            }
            match action {
                Action::SetDraft { text, rev } => {
                    if shared.draft.rev != rev {
                        let text = format!("Draft is at rev {}, not {rev}", shared.draft.rev);
                        return Err(CallError::new(Code::Stale, text));
                    }
                    shared.draft.write(text);
                }
                Action::ToggleKeyboard {} => shared.keyboard = shared.keyboard.map(|on| !on),
                Action::ToggleSidebar {} => shared.sidebar = shared.sidebar.map(|on| !on),
            }
        }
    }
    Ok(next)
}

impl Draft {
    fn write(&mut self, text: String) {
        self.text = text;
        self.rev += 1;
    }
}

impl State {
    /// `laptop` has a sidebar. Every other window behaves like a phone.
    pub fn new(name: &str) -> Self {
        let laptop = name == "laptop";
        let shared = Shared {
            draft: Draft::default(),
            keyboard: (!laptop).then_some(false),
            sidebar: laptop.then_some(false),
        };
        let off = BTreeSet::new();
        Self { shared, off }
    }

    pub fn shared(&self) -> &Shared {
        &self.shared
    }

    /// Reading the state, then the actions that work right now.
    pub fn catalog(&self) -> Vec<Described> {
        let read = Described::new::<NoArgs, Shared>("state", "Read what this window shows");
        let actions = catalog_of::<Action>().into_iter();
        std::iter::once(read)
            .chain(actions.filter(|action| self.allows(&action.method)))
            .collect()
    }

    fn allows(&self, method: &str) -> bool {
        !self.off.contains(method)
            && match method {
                "toggleKeyboard" => self.shared.keyboard.is_some(),
                "toggleSidebar" => self.shared.sidebar.is_some(),
                _ => true,
            }
    }
}

impl Action {
    /// Read a call that arrived by name.
    pub fn parse(method: &str, args: Value) -> Result<Self, CallError> {
        if !catalog_of::<Self>().iter().any(|a| a.method == method) {
            return Err(unknown(method));
        }
        crate::parse(json!({ "method": method, "args": args }))
    }
}

fn unknown(method: &str) -> CallError {
    let text = format!("This window has no action '{method}' right now");
    CallError::new(Code::UnknownAction, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_action_gives_a_new_state_or_a_reason() {
        let act = |state: &State, action| reduce(state, Event::Action(action));
        let set = |rev| Action::SetDraft {
            text: "new".into(),
            rev,
        };
        let phone = reduce(&State::new("phone"), Event::Typed("typed".into())).unwrap();
        assert_eq!(act(&phone, set(0)).err().unwrap().code, Code::Stale);
        let next = act(&phone, set(1)).unwrap();
        assert_eq!(
            (next.shared.draft.text.as_str(), next.shared.draft.rev),
            ("new", 2)
        );

        // A phone has no sidebar, and its catalog agrees.
        let error = act(&phone, Action::ToggleSidebar {}).err().unwrap();
        assert_eq!(error.code, Code::UnknownAction);
        assert!(phone.catalog().iter().all(|a| a.method != "toggleSidebar"));
        let next = act(&phone, Action::ToggleKeyboard {}).unwrap();
        assert_eq!(next.shared.keyboard, Some(true));

        // A panel that went away refuses the same action.
        let method = "toggleKeyboard".into();
        let hidden = reduce(&next, Event::Available { method, on: false }).unwrap();
        assert!(act(&hidden, Action::ToggleKeyboard {}).is_err());
    }
}

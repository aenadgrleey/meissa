//! A fake chat window. It owns its draft and decides what callers may do.
use crate::{Action, CallError, CallResult, Code, parse};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub text: String,
    pub rev: u64,
}

#[derive(Default)]
pub struct State {
    pub draft: Draft,
    pub sidebar: bool,
    pub keyboard: bool,
}

impl State {
    /// Typing and chat.setDraft both end up here.
    fn write_draft(&mut self, text: String) {
        self.draft.text = text;
        self.draft.rev += 1;
    }
}

type Handler = Box<dyn Fn(&mut State, Value) -> CallResult + Send>;

pub struct Window {
    pub state: State,
    actions: Vec<(Action, Handler)>,
    off: BTreeSet<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetDraft {
    text: String,
    /// The revision returned by chat.getDraft.
    rev: u64,
}

/// The schema and the parser come from the same type.
fn action<A: DeserializeOwned + JsonSchema>(
    method: &str,
    description: &str,
    run: impl Fn(&mut State, A) -> CallResult + Send + 'static,
) -> (Action, Handler) {
    let action = Action {
        method: method.into(),
        description: description.into(),
        args: json!(schemars::schema_for!(A)),
    };
    (
        action,
        Box::new(move |state, args| run(state, parse(args)?)),
    )
}

impl Window {
    /// `laptop` has a sidebar. Every other window behaves like a phone.
    pub fn new(name: &str) -> Self {
        let mut actions = vec![
            action(
                "chat.getDraft",
                "Read the draft in this window",
                |s, _: NoArgs| Ok(json!(s.draft)),
            ),
            action(
                "chat.setDraft",
                "Replace the draft in this window",
                |s, args: SetDraft| {
                    if s.draft.rev != args.rev {
                        let text = format!("Draft is at rev {}, not {}", s.draft.rev, args.rev);
                        return Err(CallError::new(Code::Stale, text));
                    }
                    s.write_draft(args.text);
                    Ok(json!(s.draft))
                },
            ),
        ];
        actions.push(if name == "laptop" {
            action(
                "sidebar.toggle",
                "Show or hide the sidebar",
                |s, _: NoArgs| {
                    s.sidebar = !s.sidebar;
                    Ok(json!({ "visible": s.sidebar }))
                },
            )
        } else {
            action(
                "keyboard.toggle",
                "Show or hide the keyboard",
                |s, _: NoArgs| {
                    s.keyboard = !s.keyboard;
                    Ok(json!({ "visible": s.keyboard }))
                },
            )
        });
        Self {
            state: State::default(),
            actions,
            off: BTreeSet::new(),
        }
    }

    pub fn catalog(&self) -> Vec<Action> {
        self.actions
            .iter()
            .map(|(action, _)| action)
            .filter(|a| !self.off.contains(&a.method))
            .cloned()
            .collect()
    }

    /// The user typed in this window.
    pub fn type_text(&mut self, text: &str) {
        self.state.write_draft(text.into());
    }

    /// Stands in for a slot or mini-app appearing and disappearing.
    pub fn set_available(&mut self, method: &str, available: bool) -> bool {
        if !self.actions.iter().any(|(a, _)| a.method == method) {
            return false;
        }
        if available {
            self.off.remove(method);
        } else {
            self.off.insert(method.into());
        }
        true
    }

    pub fn call(&mut self, method: &str, args: Value) -> CallResult {
        let handler = self
            .actions
            .iter()
            .find(|(a, _)| a.method == method && !self.off.contains(method))
            .map(|(_, handler)| handler)
            .ok_or_else(|| {
                let text = format!("This window has no action '{method}' right now");
                CallError::new(Code::UnknownAction, text)
            })?;
        handler(&mut self.state, args)
    }
}

//! A chat window with a mini-app table. `reduce` is the only code that changes it.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Event {
    OpenDialog(String),
    /// Index of the first visible message.
    Scroll(usize),
    Select(String),
    Panel(String),
    Type(char),
    SetDraft(String),
    EditCell {
        row: String,
        qty: u32,
    },
    /// Added in a newer version of the window. An older Machine does not know its meaning.
    Theme(String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct App {
    pub dialog: String,
    pub top: usize,
    pub draft: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub table: BTreeMap<String, Row>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub name: String,
    pub qty: u32,
    pub note: String,
}

pub fn reduce(app: &mut App, event: Event) {
    match event {
        Event::OpenDialog(id) => {
            app.dialog = id;
            app.top = 0;
            app.selected = None;
        }
        Event::Scroll(top) => app.top = top,
        Event::Select(id) => app.selected = Some(id),
        Event::Panel(name) => app.panel = Some(name),
        Event::Type(char) => app.draft.push(char),
        Event::SetDraft(text) => app.draft = text,
        Event::EditCell { row, qty } => {
            if let Some(row) = app.table.get_mut(&row) {
                row.qty = qty;
            }
        }
        Event::Theme(name) => app.theme = Some(name),
    }
}

/// Messages every device already has from the journal.
pub struct Journal(BTreeMap<String, Vec<(String, String)>>);

/// A stable ID of realistic length.
pub fn id(kind: u32, n: usize) -> String {
    format!("0198f3a2-{kind:04x}-7c31-9a4e-{n:012x}")
}

const WORDS: [&str; 12] = [
    "завтра",
    "встреча",
    "перенесли",
    "на",
    "семь",
    "посмотри",
    "договор",
    "и",
    "ответь",
    "Ане",
    "до",
    "обеда",
];

impl Default for Journal {
    fn default() -> Self {
        let text = |seed: usize| {
            let words = (0..8 + seed % 9).map(|i| WORDS[(seed * 7 + i * i + i) % WORDS.len()]);
            words.collect::<Vec<_>>().join(" ")
        };
        let dialog = |d: usize| {
            let messages = (0..100).map(|m| (id(2, d * 1000 + m), text(d * 31 + m)));
            (id(1, d), messages.collect())
        };
        Self((0..4).map(dialog).collect())
    }
}

impl Journal {
    /// What the window shows. `content` puts the visible messages in, not only their place.
    pub fn view(&self, app: &App, content: bool) -> Value {
        let mut view = json!(app);
        if content && let Some(messages) = self.0.get(&app.dialog) {
            let visible = messages.iter().skip(app.top).take(15);
            view["messages"] = visible
                .map(|(id, text)| (id.clone(), json!(text)))
                .collect();
        }
        view
    }
}

pub fn table(rows: usize) -> BTreeMap<String, Row> {
    let row = |n: usize| Row {
        name: format!("Позиция {n}"),
        qty: (n * 7 % 90) as u32,
        note: WORDS[n % WORDS.len()].into(),
    };
    (0..rows).map(|n| (id(3, n), row(n))).collect()
}

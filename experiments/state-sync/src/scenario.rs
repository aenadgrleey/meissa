//! The same behaviour for every concept.
use crate::{
    app::{App, Event, id, table},
    sync::{Concept, Session},
};
use anyhow::{Result, ensure};

pub enum Step {
    User(Event),
    Read(Vec<String>),
    Act(Event),
    /// The agent finished with this window.
    Release,
}

use Step::{Act, Read, Release, User};

pub struct Scenario {
    pub name: &'static str,
    pub start: App,
    pub steps: Vec<Step>,
}

pub struct Cost {
    pub bytes: u64,
    pub frames: u64,
    pub waits: u64,
}

fn paths(fields: &[&str]) -> Step {
    Read(fields.iter().map(|field| format!("/{field}")).collect())
}

fn typing(text: &str) -> impl Iterator<Item = Step> {
    text.chars().map(|char| User(Event::Type(char)))
}

/// The agent helped once. Then the user spends ten minutes alone with the app.
fn alone() -> Vec<Step> {
    let mut steps = vec![paths(&["dialog"]), Release];
    for dialog in 1..4 {
        steps.push(User(Event::OpenDialog(id(1, dialog))));
        steps.extend((1..15).map(|n| User(Event::Scroll(n * 3))));
        steps.push(User(Event::Select(id(2, dialog * 1000 + 40))));
        steps.push(User(Event::Panel("details".into())));
        steps.extend(typing("Привет, договор посмотрю завтра до обеда, ок?"));
        steps.push(User(Event::SetDraft(String::new())));
    }
    steps
}

/// One command: translate what I wrote.
fn command() -> Vec<Step> {
    let mut steps: Vec<_> = typing("Привет, договор посмотрю завтра").collect();
    steps.extend([
        paths(&["dialog", "draft"]),
        Act(Event::SetDraft(
            "Hi, I'll look at the contract tomorrow".into(),
        )),
        paths(&["draft"]),
        Release,
    ]);
    steps
}

/// The agent takes twelve actions while the user keeps scrolling and typing.
fn together() -> Vec<Step> {
    let mut steps = vec![];
    for n in 0..12 {
        steps.extend((0..3).map(|k| User(Event::Scroll(n * 3 + k))));
        steps.extend(typing("ещё "));
        steps.push(paths(&["dialog", "top", "draft"]));
        steps.push(match n % 3 {
            0 => Act(Event::OpenDialog(id(1, n % 4))),
            1 => Act(Event::Panel(format!("panel-{n}"))),
            _ => Act(Event::Select(id(2, n))),
        });
        steps.push(paths(&["dialog", "panel", "selected"]));
        // A program often checks the same thing twice.
        steps.push(paths(&["dialog"]));
    }
    steps.push(Release);
    steps
}

/// Twenty spoken turns. The model needs the whole screen each time.
fn voice() -> Vec<Step> {
    let mut steps = vec![];
    for n in 0..20 {
        steps.extend((0..8).map(|k| User(Event::Scroll((n * 8 + k) % 80))));
        steps.push(User(Event::Select(id(2, n))));
        steps.push(Read(vec![String::new()]));
        if n % 2 == 0 {
            steps.push(Act(Event::Panel(format!("panel-{n}"))));
        }
    }
    steps.push(Release);
    steps
}

/// A mini-app with 300 rows that exist only in the window.
fn mini_app() -> Vec<Step> {
    let row = |n: usize| id(3, n * 13 % 300);
    let edit = |n: usize| Event::EditCell {
        row: row(n),
        qty: 100 + n as u32,
    };
    let mut steps = vec![paths(&["table"])];
    for n in 0..10 {
        steps.extend((0..3).map(|k| User(edit(n * 3 + k))));
        steps.push(paths(&[&format!("table/{}", row(n * 3))]));
        steps.push(Act(edit(50 + n)));
        steps.push(paths(&[&format!("table/{}", row(50 + n))]));
    }
    steps.extend([paths(&["table"]), Release]);
    steps
}

/// The agent changes one row of the same table and needs no other.
fn one_row() -> Vec<Step> {
    let row = id(3, 150);
    let place = format!("table/{row}");
    vec![
        paths(&[&place]),
        Act(Event::EditCell { row, qty: 5 }),
        paths(&[&place]),
        Release,
    ]
}

pub fn all() -> Vec<Scenario> {
    let chat = App {
        dialog: id(1, 0),
        ..App::default()
    };
    let shop = App {
        table: table(300),
        ..chat.clone()
    };
    let scenario = |name, start: &App, steps| Scenario {
        name,
        start: start.clone(),
        steps,
    };
    vec![
        scenario("alone", &chat, alone()),
        scenario("command", &chat, command()),
        scenario("together", &chat, together()),
        scenario("voice", &chat, voice()),
        scenario("mini-app", &shop, mini_app()),
        scenario("one row", &shop, one_row()),
    ]
}

/// Fails if a program ever sees something the window does not show.
pub fn run(scenario: &Scenario, concept: Concept, content: bool, deflate: bool) -> Result<Cost> {
    let mut session = Session::new(concept, content, deflate, scenario.start.clone())?;
    for step in &scenario.steps {
        match step {
            User(event) => session.user(event.clone())?,
            Act(event) => session.act(event.clone())?,
            Release => session.release()?,
            Read(paths) => {
                let seen = session.read(paths)?;
                let shown = session.shown(paths);
                ensure!(
                    seen == shown,
                    "{concept:?} in {}: {seen:?} is not {shown:?}",
                    scenario.name
                );
            }
        }
    }
    let (up, down) = session.traffic();
    Ok(Cost {
        bytes: up.bytes + down.bytes,
        frames: up.frames + down.frames,
        waits: session.machine.waits,
    })
}

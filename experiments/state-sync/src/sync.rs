//! Ten ways to give Machine the state of a window. The program on top only reads and acts.
use crate::{
    app::{App, Event, Journal, reduce},
    link::{Link, Traffic, pair},
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Concept {
    /// Every read asks for the whole state.
    PullFull,
    /// Every read asks for the fields it needs.
    PullFields,
    /// Every change sends the whole state.
    PushFull,
    /// Every change sends what changed.
    PushPatch,
    /// The same, only while an agent works with the window.
    LeasePatch,
    /// Every event goes to Machine, which runs the same `reduce`.
    Events,
    /// The same, only while an agent works with the window.
    LeaseEvents,
    /// A read asks for the changes since the revision Machine has.
    PullPatch,
    /// The same, and the window says once that the copy is old. A fresh copy costs nothing.
    Notify,
    /// The same, only for the fields the program has read. Other changes stay in the window.
    Scoped,
}

impl Concept {
    pub const ALL: [Self; 10] = [
        Self::PullFull,
        Self::PullFields,
        Self::PushFull,
        Self::PushPatch,
        Self::LeasePatch,
        Self::Events,
        Self::LeaseEvents,
        Self::PullPatch,
        Self::Notify,
        Self::Scoped,
    ];

    fn replays(self) -> bool {
        matches!(self, Self::Events | Self::LeaseEvents)
    }

    /// Goes quiet when the agent is done.
    fn leases(self) -> bool {
        matches!(self, Self::LeasePatch | Self::LeaseEvents | Self::Scoped)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Request {
    Read,
    Fields(Vec<String>),
    Since(u64),
    /// Add fields to what this program follows, and catch up.
    Follow {
        since: Option<u64>,
        add: Vec<String>,
    },
    Release,
    Act {
        event: Event,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Update {
    Full { rev: u64, state: Value },
    Patch { from: u64, rev: u64, patch: Value },
    Event { rev: u64, event: Event },
    Fields(Map<String, Value>),
    Changed,
    Done { rev: u64 },
}

pub struct Window {
    concept: Concept,
    content: bool,
    journal: Journal,
    pub app: App,
    rev: u64,
    link: Link,
    /// What Machine should have by now.
    sent: Option<(u64, Value)>,
    leased: bool,
    told: bool,
    scope: Vec<String>,
}

pub struct Machine {
    concept: Concept,
    content: bool,
    journal: Journal,
    link: Link,
    copy: Option<(u64, Value)>,
    replica: App,
    old: bool,
    scope: Vec<String>,
    /// An older build of `reduce` that ignores events it does not know.
    pub outdated: bool,
    /// Times a program had to wait for the window before it could read.
    pub waits: u64,
}

pub struct Session {
    pub window: Window,
    pub machine: Machine,
}

impl Window {
    fn view(&self) -> Value {
        self.journal.view(&self.app, self.content)
    }

    /// The part of the state Machine keeps a copy of.
    fn followed(&self) -> Value {
        let view = self.view();
        if self.concept != Concept::Scoped {
            return view;
        }
        let value = |path: &String| Some((path.clone(), view.pointer(path)?.clone()));
        Value::Object(self.scope.iter().filter_map(value).collect())
    }

    /// The smallest update from what Machine has. `None` when nothing changed.
    fn update(&mut self, known: Option<u64>) -> Option<Update> {
        let (now, rev) = (self.followed(), self.rev);
        self.told = false;
        let mut update = Update::Full {
            rev,
            state: now.clone(),
        };
        if let Some((from, before)) = &self.sent
            && known == Some(*from)
        {
            let patch = diff(before, &now)?;
            // Replacing most of a list can cost more than sending the new one.
            if patch.to_string().len() <= now.to_string().len() {
                update = Update::Patch {
                    from: *from,
                    rev,
                    patch,
                };
            }
        }
        self.sent = Some((rev, now));
        Some(update)
    }

    fn moved(&self) -> bool {
        let differs = |(_, before): &(u64, Value)| *before != self.followed();
        self.sent.as_ref().is_some_and(differs)
    }

    fn known(&self) -> Option<u64> {
        self.sent.as_ref().map(|(rev, _)| *rev)
    }

    fn apply(&mut self, event: Event) {
        reduce(&mut self.app, event);
        self.rev += 1;
    }

    fn user(&mut self, event: Event) -> Result<()> {
        self.apply(event.clone());
        let update = match self.concept {
            Concept::PushFull => self.update(None),
            Concept::PushPatch => self.update(self.known()),
            Concept::LeasePatch if self.leased => self.update(self.known()),
            Concept::Events | Concept::LeaseEvents
                if self.leased || self.concept == Concept::Events =>
            {
                let rev = self.rev;
                Some(Update::Event { rev, event })
            }
            Concept::Notify | Concept::Scoped if !self.told && self.moved() => {
                self.told = true;
                Some(Update::Changed)
            }
            _ => None,
        };
        update.map_or(Ok(()), |update| self.link.send(&update))
    }

    fn serve(&mut self, request: Request) -> Result<()> {
        let update = match request {
            Request::Read => {
                self.leased = true;
                match self.concept.replays() {
                    true => {
                        let (rev, state) = (self.rev, json!(self.app));
                        Some(Update::Full { rev, state })
                    }
                    false => self.update(None),
                }
            }
            Request::Follow { since, add } => {
                follow(&mut self.scope, add);
                self.update(since)
            }
            Request::Since(rev) => {
                self.leased = true;
                self.update(Some(rev))
            }
            Request::Fields(paths) => {
                let view = self.view();
                let value = |path: &String| view.pointer(path).cloned().unwrap_or(Value::Null);
                let fields = paths.iter().map(|path| (path.clone(), value(path)));
                Some(Update::Fields(fields.collect()))
            }
            Request::Release => {
                self.leased = false;
                if self.concept == Concept::Scoped {
                    self.scope.clear();
                    self.sent = None;
                }
                return Ok(());
            }
            Request::Act { event } => {
                self.apply(event);
                match self.concept {
                    Concept::PushFull => self.update(None),
                    Concept::PushPatch
                    | Concept::LeasePatch
                    | Concept::PullPatch
                    | Concept::Notify
                    | Concept::Scoped
                        if self.sent.is_some() =>
                    {
                        self.update(self.known())
                    }
                    _ => None,
                }
            }
        };
        let rev = self.rev;
        self.link.send(&update.unwrap_or(Update::Done { rev }))
    }
}

impl Machine {
    /// False when the update does not fit the copy, so something was lost.
    fn absorb(&mut self, update: Update) -> Result<bool> {
        match update {
            Update::Full { rev, state } => {
                if self.concept.replays() {
                    self.replica = serde_json::from_value(state.clone())?;
                }
                self.copy = Some((rev, state));
                self.old = false;
            }
            Update::Patch { from, rev, patch } => match &mut self.copy {
                Some((known, state)) if *known == from => {
                    merge(state, patch);
                    *known = rev;
                    self.old = false;
                }
                _ => {
                    self.copy = None;
                    return Ok(false);
                }
            },
            Update::Event { rev, event } => match &mut self.copy {
                Some((known, _)) if *known + 1 == rev => {
                    *known = rev;
                    if !(self.outdated && matches!(event, Event::Theme(_))) {
                        reduce(&mut self.replica, event);
                    }
                }
                _ => {
                    self.copy = None;
                    return Ok(false);
                }
            },
            Update::Changed => self.old = true,
            Update::Done { .. } => self.old = false,
            Update::Fields(_) => bail!("Fields are never cached"),
        }
        Ok(true)
    }

    fn known(&self) -> Option<u64> {
        self.copy.as_ref().map(|(rev, _)| *rev)
    }
}

impl Session {
    pub fn new(concept: Concept, content: bool, deflate: bool, app: App) -> Result<Self> {
        let (window, machine) = pair(deflate)?;
        let mut session = Self {
            window: Window {
                concept,
                content,
                journal: Journal::default(),
                app,
                rev: 0,
                link: window,
                sent: None,
                leased: false,
                told: false,
                scope: vec![],
            },
            machine: Machine {
                concept,
                content,
                journal: Journal::default(),
                link: machine,
                copy: None,
                replica: App::default(),
                old: false,
                scope: vec![],
                outdated: false,
                waits: 0,
            },
        };
        // Pushing concepts need a base before the first change.
        if matches!(
            concept,
            Concept::PushFull | Concept::PushPatch | Concept::Events
        ) {
            session.ask(Request::Read)?;
        }
        Ok(session)
    }

    /// The user does something. The window decides what to send.
    pub fn user(&mut self, event: Event) -> Result<()> {
        self.window.user(event)
    }

    /// The connection breaks. Whatever was on its way is lost.
    pub fn reconnect(&mut self, deflate: bool) -> Result<()> {
        self.machine.link.skip_lost(&self.window.link);
        let (window, machine) = pair(deflate)?;
        self.window.link.replace(window);
        self.machine.link.replace(machine);
        self.window.told = false;
        self.machine.old = true;
        match self.machine.concept {
            Concept::PushFull | Concept::PushPatch => {
                let known = self.machine.known().map_or(Request::Read, Request::Since);
                // Nothing changed means the copy is good.
                self.ask(known)?;
            }
            Concept::Events => _ = self.ask(Request::Read)?,
            Concept::LeasePatch | Concept::LeaseEvents => self.window.leased = false,
            _ => {}
        }
        Ok(())
    }

    /// An agent stops working with this window.
    pub fn release(&mut self) -> Result<()> {
        if self.window.concept.leases() {
            self.receive()?;
            self.machine.link.send(&Request::Release)?;
            self.answer()?;
            if self.machine.concept == Concept::Scoped {
                self.machine.scope.clear();
                self.machine.copy = None;
            }
        }
        Ok(())
    }

    /// Read some fields, given as JSON pointers. An empty pointer is the whole state.
    pub fn read(&mut self, paths: &[String]) -> Result<Vec<Value>> {
        self.receive()?;
        let request = match self.machine.concept {
            Concept::PullFull => Some(Request::Read),
            Concept::PullFields => Some(Request::Fields(paths.to_vec())),
            Concept::PushFull | Concept::PushPatch | Concept::Events => None,
            Concept::LeasePatch | Concept::LeaseEvents if self.window.leased => None,
            Concept::LeaseEvents => Some(Request::Read),
            Concept::Scoped => {
                let machine = &mut self.machine;
                let covered = |path: &String| covering(&machine.scope, path).is_some();
                let mut add: Vec<_> = paths.iter().filter(|p| !covered(p)).cloned().collect();
                add.dedup();
                follow(&mut machine.scope, add.clone());
                let since = machine.known();
                let fresh = since.is_some() && !machine.old && add.is_empty();
                (!fresh).then_some(Request::Follow { since, add })
            }
            Concept::Notify if !self.machine.old && self.machine.copy.is_some() => None,
            Concept::LeasePatch | Concept::PullPatch | Concept::Notify => {
                Some(self.machine.known().map_or(Request::Read, Request::Since))
            }
        };
        let mut fields = None;
        if let Some(request) = request {
            self.machine.waits += 1;
            fields = self.ask(request)?;
        }
        if let Some(mut fields) = fields {
            let value = |path: &String| fields.remove(path).context("Missing field");
            return paths.iter().map(value).collect();
        }
        // A gap was noticed. Start again from the whole state.
        if self.machine.copy.is_none() {
            self.machine.waits += 1;
            self.ask(Request::Read)?;
        }
        let machine = &self.machine;
        if machine.concept == Concept::Scoped {
            let (_, copy) = machine.copy.as_ref().context("No copy")?;
            let value = |path: &String| {
                let base = covering(&machine.scope, path)?;
                copy.get(base)?.pointer(&path[base.len()..]).cloned()
            };
            return Ok(paths
                .iter()
                .map(|p| value(p).unwrap_or(Value::Null))
                .collect());
        }
        let view = match machine.concept.replays() {
            true => machine.journal.view(&machine.replica, machine.content),
            false => machine.copy.clone().context("No copy")?.1,
        };
        let value = |path: &String| view.pointer(path).cloned().unwrap_or(Value::Null);
        Ok(paths.iter().map(value).collect())
    }

    /// The agent acts through the window.
    pub fn act(&mut self, event: Event) -> Result<()> {
        self.receive()?;
        self.ask(Request::Act {
            event: event.clone(),
        })?;
        // The reply confirms the event, so Machine applies its own copy of it.
        let live = match self.machine.concept {
            Concept::Events => true,
            Concept::LeaseEvents => self.window.leased,
            _ => false,
        };
        if live && let Some((rev, _)) = &mut self.machine.copy {
            *rev += 1;
            reduce(&mut self.machine.replica, event);
        }
        Ok(())
    }

    /// The truth, for checking a read.
    pub fn shown(&self, paths: &[String]) -> Vec<Value> {
        let view = self.window.view();
        let value = |path: &String| view.pointer(path).cloned().unwrap_or(Value::Null);
        paths.iter().map(value).collect()
    }

    /// Bytes from the window, then bytes to it.
    pub fn traffic(&self) -> (Traffic, Traffic) {
        (self.window.link.sent, self.machine.link.sent)
    }

    fn receive(&mut self) -> Result<Option<Map<String, Value>>> {
        let mut fields = None;
        while let Some(update) = self.machine.link.next(&self.window.link)? {
            match update {
                Update::Fields(found) => fields = Some(found),
                update => _ = self.machine.absorb(update)?,
            }
        }
        Ok(fields)
    }

    fn answer(&mut self) -> Result<()> {
        while let Some(request) = self.window.link.next(&self.machine.link)? {
            self.window.serve(request)?;
        }
        Ok(())
    }

    fn ask(&mut self, request: Request) -> Result<Option<Map<String, Value>>> {
        self.machine.link.send(&request)?;
        self.answer()?;
        self.receive()
    }
}

/// The followed path that contains this one.
fn covering<'a>(scope: &'a [String], path: &str) -> Option<&'a String> {
    let contains = |base: &&String| {
        path.strip_prefix(base.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    scope.iter().find(contains)
}

/// Both sides do this, so a wider path replaces the narrower ones without being told.
fn follow(scope: &mut Vec<String>, add: Vec<String>) {
    for path in add {
        let wider = [path];
        scope.retain(|old| covering(&wider, old).is_none());
        scope.extend(wider);
    }
}

/// JSON Merge Patch. An absent field is null there, so the state never holds a null.
fn diff(from: &Value, to: &Value) -> Option<Value> {
    let (Value::Object(from), Value::Object(to)) = (from, to) else {
        return (from != to).then(|| to.clone());
    };
    let mut patch = Map::new();
    for (key, value) in to {
        let change = match from.get(key) {
            Some(before) => diff(before, value),
            None => Some(value.clone()),
        };
        patch.extend(change.map(|change| (key.clone(), change)));
    }
    let removed = from.keys().filter(|key| !to.contains_key(*key));
    patch.extend(removed.map(|key| (key.clone(), Value::Null)));
    (!patch.is_empty()).then_some(Value::Object(patch))
}

fn merge(state: &mut Value, patch: Value) {
    let Value::Object(patch) = patch else {
        *state = patch;
        return;
    };
    if !state.is_object() {
        *state = json!({});
    }
    let fields = state.as_object_mut().unwrap();
    for (key, change) in patch {
        if change.is_null() {
            fields.remove(&key);
        } else {
            merge(fields.entry(key).or_insert(Value::Null), change);
        }
    }
}

//! Optional interaction logic for desktop and terminal views.
use anyhow::{Context, Result};
use dialog_events::{DialogId, Envelope, ProviderErrorKind, Segment};
use std::{future::Future, path::PathBuf};

mod state;
pub use state::{Change, State, history};

#[derive(Debug)]
pub enum Registration {
    Claude {
        name: String,
        binary: PathBuf,
        home: PathBuf,
    },
    OpenAi {
        name: String,
        account: Option<String>,
    },
    Agent {
        name: String,
        provider: String,
        instructions: String,
    },
}

#[derive(Debug)]
pub enum Intent {
    Register(Registration),
    List,
    NewDialog(String),
    SelectDialog(DialogId),
    History,
    Send(String),
    SwitchAgent(String),
    Cancel,
    Retry,
    ResumeProvider(String),
}

/// Each dialog action has a fixed target before any I/O starts.
#[derive(Debug)]
pub enum Effect {
    Register(Registration),
    List,
    NewDialog(String),
    SelectDialog(DialogId),
    History(DialogId),
    Send(DialogId, String),
    SwitchAgent(DialogId, String),
    Cancel(DialogId),
    Retry(DialogId),
    ResumeProvider(String),
}

pub struct ProviderInfo {
    pub name: String,
    pub openai: bool,
    pub account: Option<String>,
    pub paused: Option<(ProviderErrorKind, Option<i64>)>,
}

pub struct Directory {
    pub providers: Vec<ProviderInfo>,
    pub agents: Vec<(String, String)>,
    pub dialogs: Vec<(DialogId, Segment)>,
}

/// Operations used by this app. Each instance owns an independent journal position.
pub trait Client {
    fn execute(&self, effect: Effect) -> Result<Change>;
    /// Advance the local cursor only after the consumer accepts each record.
    fn read_pending(&mut self, apply: impl FnMut(Envelope) -> Result<()>) -> Result<()>;
    /// Wait for a journal wake or a live fragment. Safe to cancel.
    fn wait(&mut self) -> impl Future<Output = Result<Option<Envelope>>>;
}

pub trait View {
    /// The change lets append-only views update without repainting old text.
    fn render(&mut self, state: &State, change: Change) -> Result<()>;
    /// None detaches this view. A dropped wait must leave unread input intact.
    fn next_intent(&mut self) -> impl Future<Output = Result<Option<Intent>>>;
}

pub struct InteractiveApp<C, V> {
    client: C,
    view: V,
    state: State,
}

impl<C: Client, V: View> InteractiveApp<C, V> {
    pub fn new(client: C, view: V) -> Self {
        Self {
            client,
            view,
            state: State::default(),
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn dispatch(&mut self, intent: Intent) -> Result<()> {
        let result = self
            .state
            .decide(intent)
            .and_then(|effect| self.client.execute(effect));
        let change = result.unwrap_or_else(|err| Change::Error(err.to_string()));
        self.state.apply(&mut self.view, change)
    }

    pub fn catch_up(&mut self) -> Result<()> {
        self.client
            .read_pending(|event| self.state.apply(&mut self.view, Change::Event(event)))
    }

    pub async fn run(&mut self) -> Result<()> {
        loop {
            self.catch_up()?;
            tokio::select! {
                input = self.view.next_intent() => match input? {
                    Some(intent) => self.dispatch(intent)?,
                    None => return Ok(()),
                },
                update = self.client.wait() => self.observe(update?)?,
            }
        }
    }

    // The single-process lab continues to display results while its host drains.
    pub async fn follow(&mut self) -> Result<()> {
        loop {
            self.catch_up()?;
            let update = self.client.wait().await?;
            self.observe(update)?;
        }
    }

    fn observe(&mut self, live: Option<Envelope>) -> Result<()> {
        if let Some(delta) = live {
            // The start may have committed while both waits were pending.
            self.catch_up()?;
            self.state.apply(&mut self.view, Change::Event(delta))?;
        }
        Ok(())
    }
}

impl State {
    fn apply(&mut self, view: &mut impl View, change: Change) -> Result<()> {
        if let Some(change) = self.reduce(change) {
            view.render(self, change)?;
        }
        Ok(())
    }

    pub fn decide(&self, intent: Intent) -> Result<Effect> {
        let selected = || self.selected.context("Select a dialog first");
        Ok(match intent {
            Intent::Register(registration) => Effect::Register(registration),
            Intent::List => Effect::List,
            Intent::NewDialog(agent) => Effect::NewDialog(agent),
            Intent::SelectDialog(id) => Effect::SelectDialog(id),
            Intent::History => Effect::History(selected()?),
            Intent::Send(text) => Effect::Send(selected()?, text),
            Intent::SwitchAgent(agent) => Effect::SwitchAgent(selected()?, agent),
            Intent::Cancel => Effect::Cancel(selected()?),
            Intent::Retry => Effect::Retry(selected()?),
            Intent::ResumeProvider(name) => Effect::ResumeProvider(name),
        })
    }
}

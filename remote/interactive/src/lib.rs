//! Optional interaction logic for desktop and terminal views.
use anyhow::{Context, Result};
use dialog_events::DialogId;
use meissa_core::MeissaClient;
pub use meissa_core::{Directory, ProfileCommand, Registration, Reply, Request as Effect};
use std::future::Future;

mod state;
pub use state::{Change, State, history};

#[derive(Debug)]
pub enum Intent {
    Register(Registration),
    Profile(ProfileCommand),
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

pub trait View {
    /// The change lets append-only views update without repainting old text.
    fn render(&mut self, state: &State, change: Change) -> Result<()>;
    /// None detaches this view. A dropped wait must leave unread input intact.
    fn next_intent(&mut self) -> impl Future<Output = Result<Option<Intent>>>;
}

pub struct InteractiveApp<V> {
    client: MeissaClient,
    view: V,
    state: State,
}

impl<V: View> InteractiveApp<V> {
    pub fn new(client: MeissaClient, view: V) -> Self {
        Self {
            client,
            view,
            state: State::default(),
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub async fn dispatch(&mut self, intent: Intent) -> Result<()> {
        let result = match self.state.decide(intent) {
            Ok(request) => self.client.request(request).await,
            Err(err) => Err(err),
        };
        let change = match result {
            Ok(reply) => Change::Reply(reply),
            Err(err) => Change::Error(err.to_string()),
        };
        self.state.apply(&mut self.view, change)
    }

    pub async fn run(&mut self) -> Result<()> {
        loop {
            tokio::select! {
                input = self.view.next_intent() => match input? {
                    Some(intent) => self.dispatch(intent).await?,
                    None => return Ok(()),
                },
                update = self.client.next_event() => {
                    self.state.apply(&mut self.view, Change::Event(update?))?;
                }
            }
        }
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
            Intent::Profile(command) => Effect::Profile(command),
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

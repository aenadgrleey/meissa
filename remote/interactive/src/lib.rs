//! Optional interaction logic for desktop and terminal views.
use anyhow::{Context, Result, bail, ensure};
use dialog_events::{DialogId, rows::Key};
pub use meissa_core::Setting;
pub use meissa_core::{Directory, Interaction, ProfileCommand, Registration, Reply, rows};
use meissa_core::{MeissaClient, Update};
pub use meissa_remote_store::{Piece, Store};
use std::future::Future;

mod state;
pub use state::{Change, State, happened};

const PAGE: u32 = 200;

#[derive(Debug)]
pub enum Intent {
    Register(Registration),
    Profile(ProfileCommand),
    ConfigureAgent(String, Setting),
    ConfigureSegment(Setting),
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

#[derive(Debug)]
pub enum Effect {
    Machine(Interaction),
    Select(DialogId),
    History(DialogId),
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
    pub fn new(client: MeissaClient, store: Store, view: V) -> Self {
        Self {
            client,
            view,
            state: State::new(store),
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub async fn dispatch(&mut self, intent: Intent) -> Result<()> {
        let change = self
            .resolve(intent)
            .await
            .unwrap_or_else(|err| Change::Error(err.to_string()));
        if let Change::Selected(id) | Change::Reply(Reply::Selected(id)) = &change {
            self.state.selected = Some(*id);
        }
        match change {
            Change::Reply(Reply::Submitted) => Ok(()),
            change => self.view.render(&self.state, change),
        }
    }

    async fn resolve(&mut self, intent: Intent) -> Result<Change> {
        match self.state.decide(intent)? {
            Effect::Select(id) => {
                self.follow(id).await?;
                Ok(Change::Selected(id))
            }
            Effect::History(id) => self.history(id).await,
            Effect::Machine(request) => {
                let reply = self.client.dispatch(request).await?;
                if let Reply::Selected(id) = &reply {
                    self.follow(*id).await?;
                }
                Ok(Change::Reply(reply))
            }
        }
    }

    async fn follow(&mut self, dialog: DialogId) -> Result<()> {
        let held = self.state.store.held(dialog)?;
        self.client.rows().follow(dialog, held).await
    }

    /// Fill every hole first. Replies come after the rows, so once a request is
    /// answered, everything Machine had by then is already in the queue.
    async fn history(&mut self, dialog: DialogId) -> Result<Change> {
        self.follow(dialog).await?;
        self.catch_up()?;
        while let Some(below) = self.hole(dialog)? {
            self.client.rows().older(dialog, below, PAGE).await?;
            self.catch_up()?;
            ensure!(
                self.hole(dialog)? != Some(below),
                "Machine did not send older messages"
            );
        }
        Ok(Change::History(self.state.store.pieces(dialog)?))
    }

    fn hole(&self, dialog: DialogId) -> Result<Option<Key>> {
        let held = self.state.store.held(dialog)?.unwrap_or_default();
        let ends = held.stretches.iter().map(|s| s.lo);
        Ok(ends.into_iter().find(|lo| *lo > Key::START))
    }

    fn catch_up(&mut self) -> Result<()> {
        while let Some(update) = self.client.buffered() {
            self.show(update)?;
        }
        Ok(())
    }

    fn show(&mut self, update: Update) -> Result<()> {
        let changes = match update {
            Update::Rows(batch) => self.state.apply(batch)?,
            Update::Draft(draft) => self.state.extend(draft)?.into_iter().collect(),
            Update::Directory(list) => vec![Change::Directory(list)],
            Update::Event(_) | Update::Approval(_) => bail!("Unexpected update"),
        };
        for change in changes {
            self.view.render(&self.state, change)?;
        }
        Ok(())
    }

    pub async fn run(&mut self) -> Result<()> {
        let known = self.state.store.known()?;
        self.client.rows().sync(known).await?;
        self.client.directory().subscribe_with_snapshot().await?;
        self.catch_up()?;
        loop {
            tokio::select! {
                input = self.view.next_intent() => match input? {
                    Some(intent) => self.dispatch(intent).await?,
                    None => return Ok(()),
                },
                update = self.client.next_update() => self.show(update?)?,
            }
        }
    }
}

impl State {
    pub fn decide(&self, intent: Intent) -> Result<Effect> {
        let selected = || self.selected.context("Select a dialog first");
        Ok(Effect::Machine(match intent {
            Intent::Register(registration) => Interaction::Register(registration),
            Intent::Profile(command) => Interaction::Profile(command),
            Intent::ConfigureAgent(agent, setting) => Interaction::ConfigureAgent(agent, setting),
            Intent::ConfigureSegment(setting) => {
                Interaction::ConfigureSegment(selected()?, setting)
            }
            Intent::List => Interaction::List,
            Intent::NewDialog(agent) => Interaction::NewDialog(agent),
            Intent::SelectDialog(id) => return Ok(Effect::Select(id)),
            Intent::History => return Ok(Effect::History(selected()?)),
            Intent::Send(text) => Interaction::Send(selected()?, text),
            Intent::SwitchAgent(agent) => Interaction::SwitchAgent(selected()?, agent),
            Intent::Cancel => Interaction::Cancel(selected()?),
            Intent::Retry => Interaction::Retry(selected()?),
            Intent::ResumeProvider(name) => Interaction::ResumeProvider(name),
        }))
    }
}

#[cfg(test)]
mod tests;

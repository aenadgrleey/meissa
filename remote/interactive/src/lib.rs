//! Optional interaction logic for desktop and terminal views.
use anyhow::{Context, Result, ensure};
use meissa_client::{
    ALL, Connection, DialogId, Interaction, Live, MeissaClient, Message, Profile, Reply, Rows,
};
use std::future::Future;

mod news;
pub use news::{Change, happened, news};

/// How much of an open dialog a window keeps ready.
const ROWS: u32 = 50;

#[derive(Debug)]
pub enum Intent {
    /// A request that needs nothing from this window.
    Ask(Interaction),
    List,
    NewDialog(String),
    SelectDialog(DialogId),
    // These concern the selected dialog.
    History,
    Send(String),
    SwitchAgent(String),
    Cancel,
    Retry,
    SetProfile(String),
    SetModel(Option<String>),
    SetInstructions(String),
}

pub trait View {
    /// The change lets append-only views update without repainting old text.
    fn render(&mut self, change: Change) -> Result<()>;
    /// None detaches this view. A dropped wait must leave unread input intact.
    fn next_intent(&mut self) -> impl Future<Output = Result<Option<Intent>>>;
}

/// A dialog this window has opened. It stays current until the window closes.
struct Opened {
    id: DialogId,
    rows: Live<Rows<Message>>,
    shown: Vec<Message>,
}

pub struct InteractiveApp<V> {
    client: MeissaClient,
    view: V,
    selected: Option<DialogId>,
    opened: Vec<Opened>,
    profiles: Live<Rows<Profile>>,
    connection: Live<Connection>,
}

impl<V: View> InteractiveApp<V> {
    pub fn new(client: MeissaClient, view: V) -> Self {
        Self {
            profiles: client.storage.profiles(),
            connection: client.connection(),
            client,
            view,
            selected: None,
            opened: Vec::new(),
        }
    }

    pub fn selected(&self) -> Option<DialogId> {
        self.selected
    }

    pub async fn dispatch(&mut self, intent: Intent) -> Result<()> {
        let change = self
            .resolve(intent)
            .await
            .unwrap_or_else(|err| Change::Error(format!("{err:#}")));
        self.view.render(change)
    }

    async fn resolve(&mut self, intent: Intent) -> Result<Change> {
        let selected = || self.selected.context("Select a dialog first");
        let MeissaClient { storage, actor, .. } = &self.client;
        Ok(match intent {
            Intent::Ask(request) => match actor.run(request).await? {
                Reply::ProviderAdded(name) => Change::ProfileAdded(name),
                Reply::AgentAdded(name) => Change::AgentAdded(name),
                // Settings have changed. Show the result as a whole.
                Reply::Directory(_) => self.list().await?,
                _ => Change::Done,
            },
            Intent::List => self.list().await?,
            Intent::NewDialog(agent) => {
                let id = actor.create_dialog(agent).await?;
                self.select(id).await?
            }
            Intent::SelectDialog(id) => self.select(id).await?,
            Intent::History => {
                let all = storage.messages(selected()?, ALL);
                Change::History(all.get().await?)
            }
            Intent::Send(text) => Change::Queued(actor.send(selected()?, text).await?),
            Intent::SwitchAgent(agent) => {
                actor.switch_agent(selected()?, agent).await?;
                Change::SwitchQueued
            }
            Intent::Cancel => {
                actor.cancel(selected()?).await?;
                Change::Done
            }
            Intent::Retry => {
                actor.retry(selected()?).await?;
                Change::Done
            }
            Intent::SetProfile(name) => {
                actor.set_profile(selected()?, name).await?;
                self.list().await?
            }
            Intent::SetModel(model) => {
                actor.set_model(selected()?, model).await?;
                self.list().await?
            }
            Intent::SetInstructions(text) => {
                actor.set_instructions(selected()?, text).await?;
                self.list().await?
            }
        })
    }

    async fn list(&self) -> Result<Change> {
        let storage = &self.client.storage;
        Ok(Change::List {
            dialogs: storage.dialogs().get().await?.rows,
            settings: storage.dialog_settings().get().await?.rows,
            agents: storage.agents().get().await?.rows,
            profiles: storage.profiles().get().await?.rows,
        })
    }

    /// An unknown dialog leaves the previous selection in place.
    async fn select(&mut self, id: DialogId) -> Result<Change> {
        if self.opened.iter().all(|open| open.id != id) {
            let rows = self.client.storage.messages(id, ROWS);
            // What is already in the dialog is not news.
            let now = rows.get().await?;
            ensure!(now.is_complete, "Machine is not running");
            let shown = now.rows;
            self.opened.push(Opened { id, rows, shown });
        }
        self.selected = Some(id);
        Ok(Change::Selected(id))
    }

    pub async fn run(&mut self) -> Result<()> {
        // Printed only when they change.
        let known = self.profiles.next().await?.rows;
        self.view.render(Change::Profiles {
            list: known,
            first: true,
        })?;
        self.connection.next().await?;
        loop {
            let rows = async {
                if self.opened.is_empty() {
                    std::future::pending().await
                }
                let waits = self
                    .opened
                    .iter_mut()
                    .map(|open| Box::pin(open.rows.next()));
                let (next, at, _) = futures_util::future::select_all(waits).await;
                (at, next)
            };
            tokio::select! {
                // Say that Machine is back before showing what it sent.
                biased;
                connection = self.connection.next() => {
                    self.view.render(Change::Connection(connection?))?;
                }
                input = self.view.next_intent() => match input? {
                    Some(intent) => self.dispatch(intent).await?,
                    None => return Ok(()),
                },
                (at, next) = rows => {
                    let next = next?;
                    // Rows that are still loading would look new when they come.
                    if next.is_complete {
                        let open = &mut self.opened[at];
                        for change in news(open.id, &open.shown, &next.rows) {
                            self.view.render(change)?;
                        }
                        open.shown = next.rows;
                    }
                }
                list = self.profiles.next() => {
                    self.view.render(Change::Profiles { list: list?.rows, first: false })?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;

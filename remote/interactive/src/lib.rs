//! Optional interaction logic for desktop and terminal views.
use anyhow::{Context, Result, ensure};
use meissa_client::{
    ALL, Connection, DialogId, Live, MeissaClient, MessageRow, ProviderInfo, Rows,
};
pub use meissa_core::{ProfileCommand, Registration, Setting};
use std::future::Future;

mod news;
pub use news::{Change, happened, news};

/// How much of an open dialog a window keeps ready.
const ROWS: u32 = 50;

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

pub trait View {
    /// The change lets append-only views update without repainting old text.
    fn render(&mut self, change: Change) -> Result<()>;
    /// None detaches this view. A dropped wait must leave unread input intact.
    fn next_intent(&mut self) -> impl Future<Output = Result<Option<Intent>>>;
}

/// A dialog this window has opened. It stays current until the window closes.
struct Opened {
    id: DialogId,
    rows: Live<Rows<MessageRow>>,
    shown: Vec<MessageRow>,
}

pub struct InteractiveApp<V> {
    client: MeissaClient,
    view: V,
    selected: Option<DialogId>,
    opened: Vec<Opened>,
    profiles: Live<Rows<ProviderInfo>>,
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
        match intent {
            Intent::Register(Registration::Agent {
                name,
                provider,
                instructions,
            }) => {
                actor.add_agent(&name, provider, instructions).await?;
                return Ok(Change::AgentAdded(name));
            }
            Intent::Register(profile) => return self.add_profile(profile).await,
            Intent::Profile(command) => match command {
                ProfileCommand::Refresh(name) => actor.check_profiles(name).await?,
                ProfileCommand::SignIn(name) => actor.sign_in(name).await?,
                ProfileCommand::SignOut(name) => actor.sign_out(name).await?,
                ProfileCommand::Rename(name, new) => actor.rename_profile(name, new).await?,
                ProfileCommand::Delete(name) => actor.delete_profile(name).await?,
            },
            Intent::ConfigureAgent(agent, setting) => match setting {
                Setting::Profile(name) => actor.set_agent_profile(agent, name).await?,
                Setting::Model(model) => actor.set_agent_model(agent, model).await?,
                Setting::Instructions(text) => actor.set_agent_instructions(agent, text).await?,
            },
            Intent::ConfigureSegment(setting) => match setting {
                Setting::Profile(name) => actor.set_profile(selected()?, name).await?,
                Setting::Model(model) => actor.set_model(selected()?, model).await?,
                Setting::Instructions(text) => actor.set_instructions(selected()?, text).await?,
            },
            Intent::List => {}
            Intent::NewDialog(agent) => {
                let id = actor.create_dialog(agent).await?;
                return self.select(id).await;
            }
            Intent::SelectDialog(id) => return self.select(id).await,
            Intent::History => {
                let all = storage.messages(selected()?, ALL);
                return Ok(Change::History(all.get().await?));
            }
            Intent::Send(text) => {
                let id = actor.send(selected()?, text).await?;
                return Ok(Change::Queued(id));
            }
            Intent::SwitchAgent(agent) => {
                actor.switch_agent(selected()?, agent).await?;
                return Ok(Change::SwitchQueued);
            }
            Intent::Cancel => {
                actor.cancel(selected()?).await?;
                return Ok(Change::Done);
            }
            Intent::Retry => {
                actor.retry(selected()?).await?;
                return Ok(Change::Done);
            }
            Intent::ResumeProvider(name) => {
                actor.resume_profile(name).await?;
                return Ok(Change::Done);
            }
        }
        // Commands that change settings show the result as a whole.
        let dialogs = storage.dialogs().get().await?.rows;
        let settings = storage.dialog_settings().get().await?.rows;
        Ok(Change::List {
            dialogs: dialogs
                .into_iter()
                .map(|dialog| {
                    let own = settings.iter().find(|s| s.dialog == dialog.id);
                    let own = own.map(|s| s.settings.clone()).unwrap_or_default();
                    (dialog, own)
                })
                .collect(),
            agents: storage.agents().get().await?.rows,
            profiles: storage.profiles().get().await?.rows,
        })
    }

    async fn add_profile(&self, registration: Registration) -> Result<Change> {
        let actor = &self.client.actor;
        let name = match registration {
            Registration::Codex { name } => {
                actor.add_chatgpt(&name).await?;
                name
            }
            Registration::OpenAi { name, account } => {
                actor.add_openai(&name, account).await?;
                name
            }
            Registration::OpenAiApiKey { name, key_name } => {
                actor.add_api_key(&name, key_name).await?;
                name
            }
            Registration::Claude {
                name,
                binary,
                home,
                anthropic_profile_name: profile,
            } => {
                actor.add_claude(&name, binary, home, profile).await?;
                name
            }
            Registration::Agent { .. } => unreachable!("Handled by the caller"),
        };
        Ok(Change::ProfileAdded(name))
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

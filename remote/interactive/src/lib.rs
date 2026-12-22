//! Optional interaction logic for desktop and terminal views.
use anyhow::{Context, Result, ensure};
use dialog_events::DialogId;
pub use meissa_core::Setting;
pub use meissa_core::{Directory, Interaction, ProfileCommand, Registration, Reply};
use meissa_core::{MeissaClient, Update};
use std::future::Future;

mod state;
pub use state::{Change, State, history};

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
        let change = self
            .resolve(intent)
            .await
            .unwrap_or_else(|err| Change::Error(err.to_string()));
        self.state.apply(&mut self.view, change)
    }

    async fn resolve(&mut self, intent: Intent) -> Result<Change> {
        // Another window can share a new ID before its publication reaches us.
        if let Intent::SelectDialog(id) = &intent
            && !self.state.dialogs.contains(id)
        {
            let snapshot = self.client.directory().get().await?;
            self.state.reduce(Change::Directory(snapshot));
        }
        Ok(match self.state.decide(intent)? {
            Effect::Select(id) => Change::Selected(id),
            Effect::Machine(request) => Change::Reply(self.client.dispatch(request).await?),
        })
    }

    pub async fn run(&mut self) -> Result<()> {
        let initial = self.client.directory().subscribe_with_snapshot().await?;
        self.state.reduce(Change::Directory(initial));
        loop {
            tokio::select! {
                input = self.view.next_intent() => match input? {
                    Some(intent) => self.dispatch(intent).await?,
                    None => return Ok(()),
                },
                update = self.client.next_update() => {
                    let change = match update? {
                        Update::Event(event) => Change::Event(event),
                        Update::Directory(list) => Change::Directory(list),
                        Update::Approval(_) => anyhow::bail!("Unexpected approval request"),
                    };
                    self.state.apply(&mut self.view, change)?;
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
        Ok(Effect::Machine(match intent {
            Intent::Register(registration) => Interaction::Register(registration),
            Intent::Profile(command) => Interaction::Profile(command),
            Intent::ConfigureAgent(agent, setting) => Interaction::ConfigureAgent(agent, setting),
            Intent::ConfigureSegment(setting) => {
                Interaction::ConfigureSegment(selected()?, setting)
            }
            Intent::List => Interaction::List,
            Intent::NewDialog(agent) => Interaction::NewDialog(agent),
            Intent::SelectDialog(id) => {
                ensure!(self.dialogs.contains(&id), "Unknown dialog");
                return Ok(Effect::Select(id));
            }
            Intent::History => Interaction::History(selected()?),
            Intent::Send(text) => Interaction::Send(selected()?, text),
            Intent::SwitchAgent(agent) => Interaction::SwitchAgent(selected()?, agent),
            Intent::Cancel => Interaction::Cancel(selected()?),
            Intent::Retry => Interaction::Retry(selected()?),
            Intent::ResumeProvider(name) => Interaction::ResumeProvider(name),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dialog_events::Segment;
    use meissa_core::{Frame, local_pair};
    use uuid::Uuid;

    struct TestView;
    impl View for TestView {
        fn render(&mut self, _: &State, change: Change) -> Result<()> {
            match change {
                Change::Selected(_) => Ok(()),
                Change::Error(err) => anyhow::bail!(err),
                _ => anyhow::bail!("Unexpected change"),
            }
        }

        async fn next_intent(&mut self) -> Result<Option<Intent>> {
            Ok(None)
        }
    }

    #[tokio::test]
    async fn missing_id_refreshes_the_index_but_known_ids_work_offline() -> Result<()> {
        let (client, mut peer) = local_pair();
        peer.write(Frame::Ready { has_agents: true }).await?;
        let mut app = InteractiveApp::new(client.await?, TestView);
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let snapshot = || Directory {
            providers: vec![],
            agents: vec![],
            agent_settings: Default::default(),
            segment_settings: Default::default(),
            dialogs: [first, second]
                .into_iter()
                .map(|id| {
                    (
                        id,
                        Segment {
                            id: Uuid::new_v4(),
                            agent: "writer".into(),
                        },
                    )
                })
                .collect(),
        };
        for id in [first, Uuid::new_v4()] {
            let respond = async {
                assert!(matches!(peer.read().await?, Some(Interaction::List)));
                peer.write(Frame::Result(Ok(Reply::Directory(snapshot()))))
                    .await
            };
            let (selection, response) =
                tokio::join!(app.dispatch(Intent::SelectDialog(id)), respond);
            response?;
            if id == first {
                selection?;
            } else {
                assert_eq!(selection.unwrap_err().to_string(), "Unknown dialog");
            }
            assert_eq!(app.state().selected, Some(first));
        }
        drop(peer);
        app.dispatch(Intent::SelectDialog(second)).await?;
        assert_eq!(app.state().selected, Some(second));
        Ok(())
    }
}

//! One local peer, with its own journal cursor and live subscription.
use anyhow::{Context, Result, ensure};
use dialog_orchestrator::{
    AgentRegistry, AuthAction, Envelope, Event, MachineStore, ProviderAvailability, ProviderConfig,
    ProviderRegistry, Segment,
};
use dialog_orchestrator::{Approval, Drafts, ExecRegistration, Recipient, RowReader};
use meissa_core::{
    Directory, ExecPrompt, Frame, Handler, ServerConnection, Setting, Turn,
    rows::{Agent, DialogSettings, Draft, Held, Key, Known, Profile, Views},
};
use std::{collections::HashMap, path::PathBuf};
use tokio::sync::mpsc;
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

pub struct Session {
    store: MachineStore,
    agents: AgentRegistry,
    providers: ProviderRegistry,
    changes: watch::Receiver<i64>,
    live: broadcast::Receiver<Envelope>,
    seen: i64,
    watching: bool,
    recipient: Recipient,
    registration: Option<ExecRegistration>,
    pending: Option<Approval>,
    prompts: mpsc::Sender<Approval>,
    requests: Option<mpsc::Receiver<Approval>>,
    drafts: watch::Receiver<Drafts>,
    rows: Option<Rows>,
}

/// A connection that receives rows gets no events.
struct Rows {
    reader: RowReader,
    /// How much of each unfinished answer has been sent.
    drafts: HashMap<Uuid, (Uuid, usize)>,
    /// What was sent last.
    views: Views,
    /// Something in the views may have changed.
    stale: bool,
}

impl Session {
    pub fn new(store: MachineStore) -> Self {
        let (prompts, requests) = mpsc::channel(1);
        let mut changes = store.subscribe();
        let seen = *changes.borrow_and_update();
        Self {
            registration: None,
            pending: None,
            prompts,
            requests: Some(requests),
            agents: AgentRegistry::open(store.clone()),
            providers: ProviderRegistry::open(store.clone()),
            changes,
            live: store.live(),
            drafts: store.drafts(),
            rows: None,
            seen,
            watching: false,
            recipient: Recipient::Remote(Uuid::new_v4()),
            store,
        }
    }

    pub fn has_agents(&self) -> Result<bool> {
        Ok(!self.agents.list()?.is_empty())
    }

    fn views(&self) -> Result<Views> {
        let now = self.directory()?;
        let agents = now.agent_settings.into_iter();
        let dialogs = now.segment_settings.into_iter();
        Ok(Views {
            agents: Some(
                agents
                    .map(|(name, own)| Agent {
                        name,
                        profile: own.profile,
                        model: own.model,
                        instructions: own.instructions,
                    })
                    .collect(),
            ),
            dialog_settings: Some(
                dialogs
                    .map(|(dialog, own)| DialogSettings {
                        dialog,
                        profile: own.profile,
                        model: own.model,
                        instructions: own.instructions,
                    })
                    .collect(),
            ),
            profiles: Some(now.providers),
        })
    }

    fn directory(&self) -> Result<Directory> {
        let mut availability = ProviderAvailability::default();
        let mut dialogs = Vec::new();
        let mut segment_settings = std::collections::BTreeMap::new();
        let visible = self.store.projections().directory_entries(self.recipient)?;
        let mut active = self.agents.active_segments()?;
        for (dialog, event) in visible {
            availability.apply(&event);
            if let Event::Created(_) = event {
                let (segment, settings) =
                    active.remove(&dialog).context("Missing active segment")?;
                segment_settings.insert(dialog, settings);
                dialogs.push((dialog, segment));
            }
        }
        let mut providers = Vec::new();
        for auth in self.store.projections().auth_profiles()? {
            let name = auth.name.clone();
            let config = self.providers.get(&name)?;
            providers.push(Profile {
                paused: availability.get(&auth.profile_id).cloned(),
                refreshing: self.store.refreshing(&auth.profile_id),
                auth,
                openai: !matches!(config, ProviderConfig::Claude { .. }),
                account: match config {
                    ProviderConfig::OpenAi { account } => account,
                    ProviderConfig::OpenAiApiKey { .. } => Some("API key".into()),
                    _ => None,
                },
                name,
            });
        }
        let agent_settings = self.agents.settings()?;
        let agents = agent_settings
            .iter()
            .map(|(name, settings)| {
                (
                    name.clone(),
                    settings
                        .profile
                        .clone()
                        .unwrap_or_else(|| "[missing]".into()),
                )
            })
            .collect();
        Ok(Directory {
            providers,
            agents,
            agent_settings,
            segment_settings,
            dialogs,
        })
    }

    fn queue_auth(&self, name: Option<&str>, action: AuthAction) -> Result<Directory> {
        self.store.request_auth(name, action)?;
        self.directory()
    }

    fn set(&self, dialog: Uuid, setting: Setting) -> Result<Directory> {
        self.agents.configure_segment(dialog, setting)?;
        self.directory()
    }

    fn set_agent(&self, agent: &str, setting: Setting) -> Result<Directory> {
        self.agents.configure(agent, setting)?;
        self.directory()
    }

    fn reader(&mut self) -> Result<&mut RowReader> {
        let rows = self.rows.as_mut().context("Turn rows on first")?;
        Ok(&mut rows.reader)
    }

    fn views_changed(&mut self) {
        if let Some(rows) = &mut self.rows {
            rows.stale = true;
        }
    }

    /// Drafts are read before the rows and sent after them. So the start of
    /// every draft is already in the batch, and a Remote can drop a draft whose
    /// answer has ended meanwhile.
    async fn send_rows(&mut self, socket: &mut ServerConnection) -> Result<()> {
        let Some(rows) = &mut self.rows else {
            return Ok(());
        };
        let mut drafts = Vec::new();
        for (dialog, (attempt, text)) in &*self.drafts.borrow_and_update() {
            if !rows.reader.follows(*dialog) {
                continue;
            }
            let sent = rows.drafts.entry(*dialog).or_insert((*attempt, 0));
            if sent.0 != *attempt {
                *sent = (*attempt, 0);
            }
            if sent.1 < text.len() {
                drafts.push(Draft {
                    dialog: *dialog,
                    attempt: *attempt,
                    at: sent.1,
                    text: text[sent.1..].to_owned(),
                });
                sent.1 = text.len();
            }
        }
        if let Some(batch) = self.store.projections().changes(&mut rows.reader)? {
            socket.write(Frame::Rows(batch)).await?;
        }
        if std::mem::take(&mut rows.stale) {
            let now = self.views()?;
            let rows = self.rows.as_mut().context("Turn rows on first")?;
            let changed = rows.views.update(now);
            if changed != Views::default() {
                socket.write(Frame::Views(changed)).await?;
            }
        }
        for draft in drafts {
            socket.write(Frame::Draft(draft)).await?;
        }
        Ok(())
    }

    pub async fn serve(mut self, mut socket: ServerConnection) -> Result<()> {
        let mut prompts = self.requests.take().unwrap();
        let mut directory = self.store.directory_changes();
        socket
            .write(Frame::<Event>::Ready {
                has_agents: self.has_agents()?,
            })
            .await?;
        loop {
            tokio::select! {
                command = socket.read() => {
                    let Some(op) = command? else { return Ok(()) };
                    let result = self.handle(op).map_err(|e| e.to_string());
                    self.views_changed();
                    self.send_rows(&mut socket).await?;
                    socket.write(Frame::<Event>::Result(result)).await?;
                }
                changed = directory.changed(), if self.watching || self.rows.is_some() => {
                    changed?;
                    self.views_changed();
                    self.send_rows(&mut socket).await?;
                    if self.watching {
                        socket.write(Frame::<Event>::Directory(self.directory()?)).await?;
                    }
                }
                Some(prompt) = prompts.recv() => {
                    self.read_pending(&mut socket).await?;
                    let request = ExecPrompt {
                        call_id: prompt.id, cwd: prompt.cwd.clone(), argv: prompt.argv.clone()
                    };
                    self.pending = Some(prompt);
                    socket.write(Frame::<Event>::Approval(request)).await?;
                }
                live = self.wait() => {
                    // A delta can wake us before the notification for its start.
                    self.read_pending(&mut socket).await?;
                    if let Some(delta) = live? {
                        publish(&mut socket, self.recipient, delta).await?;
                    }
                }
            }
        }
    }

    async fn read_pending(&mut self, socket: &mut ServerConnection) -> Result<()> {
        let through = *self.changes.borrow_and_update();
        let mut changed = false;
        while self.seen < through {
            let page = self.store.journal().page(self.seen, through, 256)?;
            ensure!(!page.is_empty(), "Missing journal records");
            for record in page {
                changed |= matches!(
                    record.envelope.event,
                    Event::AuthProfile(_)
                        | Event::ResumeProvider(_)
                        | Event::ProviderFailed { .. }
                        | Event::SummaryFinished { .. }
                        | Event::Switched
                        | Event::Created(_)
                );
                if self.rows.is_none() {
                    publish(socket, self.recipient, record.envelope).await?;
                }
                self.seen = record.seq;
            }
        }
        if changed {
            self.views_changed();
        }
        self.send_rows(socket).await?;
        if changed && self.watching {
            socket
                .write(Frame::<Event>::Directory(self.directory()?))
                .await?;
        }
        Ok(())
    }

    async fn wait(&mut self) -> Result<Option<Envelope>> {
        if *self.changes.borrow() > self.seen {
            return Ok(None);
        }
        tokio::select! {
            result = self.changes.changed() => { result?; Ok(None) }
            changed = self.drafts.changed(), if self.rows.is_some() => { changed?; Ok(None) }
            event = self.live.recv(), if self.rows.is_none() => match event {
                Ok(delta) => Ok(Some(delta)),
                Err(broadcast::error::RecvError::Lagged(_)) => Ok(None),
                Err(e) => Err(e.into()),
            }
        }
    }
}

impl Handler for Session {
    fn create_dialog(&mut self, agent: String) -> Result<Uuid> {
        let id = Uuid::new_v4();
        self.store.append(id, Event::Created(segment(agent)))?;
        Ok(id)
    }

    fn send(&mut self, dialog: Uuid, text: String) -> Result<Uuid> {
        let id = Uuid::new_v4();
        self.store.append(dialog, Event::Message(id, text))?;
        Ok(id)
    }

    fn switch_agent(&mut self, dialog: Uuid, agent: String) -> Result<()> {
        self.store.append(dialog, Event::Switch(segment(agent)))?;
        Ok(())
    }

    fn cancel(&mut self, dialog: Uuid) -> Result<()> {
        self.store.append(dialog, Event::Cancel)?;
        Ok(())
    }

    fn retry(&mut self, dialog: Uuid) -> Result<()> {
        self.store.append(dialog, Event::Retry)?;
        Ok(())
    }

    fn set_profile(&mut self, dialog: Uuid, profile: String) -> Result<Directory> {
        self.set(dialog, Setting::Profile(profile))
    }

    fn set_model(&mut self, dialog: Uuid, model: Option<String>) -> Result<Directory> {
        self.set(dialog, Setting::Model(model))
    }

    fn set_instructions(&mut self, dialog: Uuid, text: String) -> Result<Directory> {
        self.set(dialog, Setting::Instructions(text))
    }

    fn add_agent(&mut self, name: String, profile: String, text: String) -> Result<String> {
        self.providers.get(&profile)?;
        self.agents.add(&name, &profile, &text)?;
        Ok(name)
    }

    fn set_agent_profile(&mut self, agent: String, profile: String) -> Result<Directory> {
        self.set_agent(&agent, Setting::Profile(profile))
    }

    fn set_agent_model(&mut self, agent: String, model: Option<String>) -> Result<Directory> {
        self.set_agent(&agent, Setting::Model(model))
    }

    fn set_agent_instructions(&mut self, agent: String, text: String) -> Result<Directory> {
        self.set_agent(&agent, Setting::Instructions(text))
    }

    fn add_chatgpt(&mut self, name: String) -> Result<String> {
        let account = Some(Uuid::new_v4().to_string());
        self.add_openai(name, account)
    }

    fn add_openai(&mut self, name: String, account: Option<String>) -> Result<String> {
        self.providers
            .add(&name, ProviderConfig::OpenAi { account })?;
        Ok(name)
    }

    fn add_api_key(&mut self, name: String, key_name: String) -> Result<String> {
        self.providers
            .add(&name, ProviderConfig::OpenAiApiKey { key_name })?;
        Ok(name)
    }

    fn add_claude(
        &mut self,
        name: String,
        binary: PathBuf,
        home: PathBuf,
        anthropic_profile_name: Option<String>,
    ) -> Result<String> {
        let config = ProviderConfig::Claude {
            binary,
            home,
            anthropic_profile_name,
        };
        self.providers.add(&name, config)?;
        Ok(name)
    }

    fn sign_in(&mut self, name: String) -> Result<Directory> {
        self.queue_auth(Some(&name), AuthAction::SignIn)
    }

    fn sign_out(&mut self, name: String) -> Result<Directory> {
        self.queue_auth(Some(&name), AuthAction::SignOut)
    }

    fn check_profile(&mut self, name: String) -> Result<Directory> {
        self.queue_auth(Some(&name), AuthAction::Refresh)
    }

    fn check_profiles(&mut self) -> Result<Directory> {
        self.queue_auth(None, AuthAction::Refresh)
    }

    fn rename_profile(&mut self, name: String, new_name: String) -> Result<Directory> {
        self.providers.rename(&name, &new_name)?;
        self.directory()
    }

    fn delete_profile(&mut self, name: String) -> Result<Directory> {
        self.providers.delete(&name)?;
        self.directory()
    }

    fn resume_profile(&mut self, name: String) -> Result<()> {
        self.store
            .append(Uuid::nil(), Event::ResumeProvider(name))?;
        Ok(())
    }

    fn list(&mut self) -> Result<Directory> {
        self.directory()
    }

    fn watch_directory(&mut self) -> Result<()> {
        self.watching = true;
        Ok(())
    }

    fn unwatch_directory(&mut self) -> Result<()> {
        self.watching = false;
        Ok(())
    }

    fn create_with_history(&mut self, agent: String, turns: Vec<Turn>) -> Result<Uuid> {
        let id = Uuid::new_v4();
        let turns = turns.into_iter().map(|turn| (turn.user, turn.assistant));
        let context = turns.collect::<Vec<_>>();
        self.store
            .create_with_context(id, segment(agent), &context)?;
        Ok(id)
    }

    fn history(&mut self, dialog: Uuid) -> Result<Vec<Event>> {
        ensure!(
            self.store.projections().has_dialog(dialog)?,
            "Unknown dialog"
        );
        let through = *self.changes.borrow();
        let mut after = 0;
        let mut events = Vec::new();
        while after != through {
            let journal = self.store.journal();
            let page = journal.dialog_page(dialog, after, through, 256)?;
            let Some(last) = page.last() else { break };
            after = last.seq;
            events.extend(
                page.into_iter()
                    .filter(|r| r.envelope.for_publication(self.recipient).is_some())
                    .map(|r| r.envelope.event),
            );
        }
        Ok(events)
    }

    fn send_exec(&mut self, dialog: Uuid, text: String, cwd: PathBuf) -> Result<Uuid> {
        ensure!(
            self.registration.is_none(),
            "Only one exec request per connection"
        );
        let prompts = self.prompts.clone();
        let registration = self.store.send_with_exec(dialog, text, cwd, prompts)?;
        let message = registration.message;
        self.registration = Some(registration);
        Ok(message)
    }

    fn decide_exec(&mut self, call: Uuid, allow: bool) -> Result<()> {
        let approval = self
            .pending
            .take_if(|p| p.id == call)
            .context("No matching exec request")?;
        ensure!(
            approval.decision.send(allow).is_ok(),
            "Exec request expired"
        );
        Ok(())
    }

    fn cancel_answer(&mut self, dialog: Uuid, start: Uuid) -> Result<()> {
        self.store.cancel_answer(dialog, start)?;
        Ok(())
    }

    fn sync_rows(&mut self, known: Option<Known>) -> Result<()> {
        ensure!(self.rows.is_none(), "Rows are already on");
        self.rows = Some(Rows {
            reader: RowReader::new(known),
            drafts: HashMap::new(),
            views: Views::default(),
            stale: true,
        });
        Ok(())
    }

    fn follow_dialog(&mut self, dialog: Uuid, held: Option<Held>) -> Result<()> {
        ensure!(
            self.store.projections().has_dialog(dialog)?,
            "Unknown dialog"
        );
        self.reader()?.follow(dialog, held);
        Ok(())
    }

    fn leave_dialog(&mut self, dialog: Uuid) -> Result<()> {
        self.reader()?.leave(dialog);
        Ok(())
    }

    fn load_older(&mut self, dialog: Uuid, below: Key, limit: u32) -> Result<()> {
        self.reader()?.older(dialog, below, limit)
    }
}

fn segment(agent: String) -> Segment {
    Segment {
        id: Uuid::new_v4(),
        agent,
    }
}

async fn publish(
    socket: &mut ServerConnection,
    recipient: Recipient,
    event: Envelope,
) -> Result<()> {
    if let Some(publication) = event.into_publication(recipient) {
        socket.write(Frame::Event(publication)).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use meissa_core::{Connection, Interaction, Reply};

    #[tokio::test]
    async fn dispatch_journals_only_the_durable_command() -> Result<()> {
        // No scheduler here. Refresh can enqueue work but cannot contact a provider.
        let fixture = tempfile::tempdir()?;
        let path = fixture.path().join("dispatch.db");
        let store = MachineStore::open(&path)?;
        let mut session = Session::new(store.clone());
        session
            .providers
            .add("local", ProviderConfig::OpenAi { account: None })?;
        session.agents.add("writer", "local", "")?;
        let Reply::Selected(id) = session.handle(Interaction::CreateDialog("writer".into()))?
        else {
            anyhow::bail!("Expected a selected dialog");
        };
        let before = *store.subscribe().borrow();
        for method in [
            "directory.get",
            "auth_profiles.refresh_all",
            "directory.subscribe",
        ] {
            session.handle(Interaction::from_call(method, Default::default())?)?;
        }
        assert!(store.journal().since(before)?.is_empty());
        let Reply::Queued(message) = session.handle(Interaction::Send(id, "hello".into()))? else {
            anyhow::bail!("Expected a receipt");
        };
        let rows = store.journal().since(before)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].envelope.dialog, id);
        assert!(
            matches!(&rows[0].envelope.event, Event::Message(saved, text)
            if *saved == message && !saved.is_nil() && text == "hello")
        );
        drop(session);
        drop(store);
        let reopened = MachineStore::open(&path)?;
        assert_eq!(reopened.journal().since(before)?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn paging_preserves_unread_records_and_isolates_dialog_history() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = MachineStore::open(&fixture.path().join("pages.db"))?;
        let mut client = Session::new(store.clone());
        client
            .providers
            .add("local", ProviderConfig::OpenAi { account: None })?;
        client.agents.add("writer", "local", "")?;
        let mut create = || -> Result<Uuid> {
            let Reply::Selected(id) = client.handle(Interaction::CreateDialog("writer".into()))?
            else {
                anyhow::bail!("Expected a selected dialog");
            };
            Ok(id)
        };
        let a = create()?;
        let b = create()?;
        for i in 0..260 {
            client.handle(Interaction::Send(a, i.to_string()))?;
        }
        client.handle(Interaction::Send(b, "private to B".into()))?;
        let boundary = *store.subscribe().borrow();
        client.handle(Interaction::Send(a, "later".into()))?;
        assert_eq!(store.journal().dialog_page(a, 0, boundary, 500)?.len(), 261);
        assert!(client.handle(Interaction::History(Uuid::nil())).is_err());
        assert!(client.handle(Interaction::History(Uuid::new_v4())).is_err());
        let Reply::History(items) = client.handle(Interaction::History(a))? else {
            anyhow::bail!("Expected history");
        };
        assert_eq!(items.len(), 262);
        assert!(matches!(items.last(), Some(Event::Message(_, t)) if t=="later"));
        assert!(
            !items
                .iter()
                .any(|e| matches!(e,Event::Message(_,t) if t=="private to B"))
        );

        let pair = || -> Result<_> {
            let (a, b) = tokio::net::UnixStream::pair()?;
            Ok((
                ServerConnection::Socket(Connection::new(a)?),
                Connection::new(b)?,
            ))
        };
        let (mut broken, reader) = pair()?;
        drop(reader);
        assert!(client.read_pending(&mut broken).await.is_err());
        assert_eq!(client.seen, 1); // Private profile creation is skipped.
        let (mut sender, mut reader) = pair()?;
        let expected = store.journal().since(client.seen)?;
        let read = async {
            for record in &expected {
                let Some(Frame::Event(event)) = reader.read::<Frame>().await? else {
                    anyhow::bail!("Expected event")
                };
                assert_eq!(event.id, record.envelope.id);
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(client.read_pending(&mut sender), read)?;
        assert_eq!(client.seen, expected.last().unwrap().seq);
        Ok(())
    }
}

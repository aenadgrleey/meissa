//! One local peer, with its own journal cursor and live subscription.
use anyhow::{Context, Result, ensure};
use dialog_orchestrator::{
    AgentRegistry, AuthAction, Envelope, Event, MachineStore, ProviderAvailability, ProviderConfig,
    ProviderRegistry, Retention, Segment,
};
use dialog_orchestrator::{Approval, Drafts, ExecRegistration, Recipient, RowReader};
use meissa_core::{
    Directory, Frame, Interaction, MachineInput, ProviderInfo, Reply, ServerConnection,
    SessionEvent, Setting,
};
use meissa_core::{ExecPrompt, rows::Draft};
use std::collections::HashMap;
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
            providers.push(ProviderInfo {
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

    fn dispatch(&mut self, interaction: Interaction) -> Result<Reply> {
        match interaction.into_event() {
            MachineInput::Dialog(dialog, event) => {
                let receipt = match &event {
                    Event::Created(_) => Reply::Selected(dialog),
                    Event::Message(id, _) => Reply::Queued(*id),
                    Event::Switch(_) => Reply::SwitchQueued,
                    _ => Reply::Submitted,
                };
                // MachineStore checks kind, target and retention before committing.
                self.store.append(dialog, event)?;
                Ok(receipt)
            }
            MachineInput::Session(event) => {
                ensure!(
                    event.retention() == Retention::Ephemeral,
                    "Expected a session event"
                );
                self.handle_session(event)
            }
        }
    }

    fn handle_session(&mut self, event: SessionEvent) -> Result<Reply> {
        use SessionEvent::*;
        match event {
            AddClaude {
                name,
                binary,
                home,
                anthropic_profile_name,
            } => {
                self.providers.add(
                    &name,
                    ProviderConfig::Claude {
                        binary,
                        home,
                        anthropic_profile_name,
                    },
                )?;
                return Ok(Reply::ProviderAdded(name));
            }
            AddApiKey { name, key_name } => {
                self.providers
                    .add(&name, ProviderConfig::OpenAiApiKey { key_name })?;
                return Ok(Reply::ProviderAdded(name));
            }
            AddCodex { name } => {
                self.providers.add(
                    &name,
                    ProviderConfig::OpenAi {
                        account: Some(Uuid::new_v4().to_string()),
                    },
                )?;
                return Ok(Reply::ProviderAdded(name));
            }
            AddOpenAi { name, account } => {
                self.providers
                    .add(&name, ProviderConfig::OpenAi { account })?;
                return Ok(Reply::ProviderAdded(name));
            }
            AddAgent {
                name,
                provider,
                instructions,
            } => {
                self.providers.get(&provider)?;
                self.agents.add(&name, &provider, &instructions)?;
                return Ok(Reply::AgentAdded(name));
            }
            Refresh { name } => self.store.request_auth(Some(&name), AuthAction::Refresh)?,
            RefreshAll => self.store.request_auth(None, AuthAction::Refresh)?,
            SignIn { name } => self.store.request_auth(Some(&name), AuthAction::SignIn)?,
            SignOut { name } => self.store.request_auth(Some(&name), AuthAction::SignOut)?,
            Rename { name, new_name } => self.providers.rename(&name, &new_name)?,
            Delete { name } => self.providers.delete(&name)?,
            SetAgentProfile { agent, profile } => {
                self.agents.configure(&agent, Setting::Profile(profile))?
            }
            SetAgentModel { agent, model } => {
                self.agents.configure(&agent, Setting::Model(model))?
            }
            SetAgentInstructions {
                agent,
                instructions,
            } => self
                .agents
                .configure(&agent, Setting::Instructions(instructions))?,
            SetSegmentProfile { dialog, profile } => self
                .agents
                .configure_segment(dialog, Setting::Profile(profile))?,
            SetSegmentModel { dialog, model } => self
                .agents
                .configure_segment(dialog, Setting::Model(model))?,
            SetSegmentInstructions {
                dialog,
                instructions,
            } => self
                .agents
                .configure_segment(dialog, Setting::Instructions(instructions))?,
            Subscribe | Unsubscribe => {
                self.watching = matches!(event, Subscribe);
                return Ok(Reply::Submitted);
            }
            List => {}
            WithHistory { agent, turns } => {
                let id = Uuid::new_v4();
                let segment = Segment {
                    id: Uuid::new_v4(),
                    agent,
                };
                let context = turns
                    .into_iter()
                    .map(|turn| (turn.user, turn.assistant))
                    .collect::<Vec<_>>();
                self.store.create_with_context(id, segment, &context)?;
                return Ok(Reply::Selected(id));
            }
            History { dialog: id } => {
                ensure!(self.store.projections().has_dialog(id)?, "Unknown dialog");
                let through = *self.changes.borrow();
                let mut after = 0;
                let mut events = Vec::new();
                loop {
                    let page = self.store.journal().dialog_page(id, after, through, 256)?;
                    let Some(last) = page.last() else { break };
                    after = last.seq;
                    events.extend(
                        page.into_iter()
                            .filter(|r| r.envelope.for_publication(self.recipient).is_some())
                            .map(|r| r.envelope.event),
                    );
                    if after == through {
                        break;
                    }
                }
                return Ok(Reply::History(events));
            }
            SendExec {
                dialog: id,
                text,
                cwd,
            } => {
                ensure!(
                    self.registration.is_none(),
                    "Only one exec request per connection"
                );
                let registration =
                    self.store
                        .send_with_exec(id, text, cwd, self.prompts.clone())?;
                let message = registration.message;
                self.registration = Some(registration);
                return Ok(Reply::Queued(message));
            }
            DecideExec { call: id, allow } => {
                let approval = self
                    .pending
                    .take_if(|p| p.id == id)
                    .context("No matching exec request")?;
                ensure!(
                    approval.decision.send(allow).is_ok(),
                    "Exec request expired"
                );
                return Ok(Reply::Submitted);
            }
            SyncRows { known } => {
                ensure!(self.rows.is_none(), "Rows are already on");
                self.rows = Some(Rows {
                    reader: RowReader::new(known),
                    drafts: HashMap::new(),
                });
                return Ok(Reply::Submitted);
            }
            FollowDialog { dialog, held } => {
                ensure!(
                    self.store.projections().has_dialog(dialog)?,
                    "Unknown dialog"
                );
                self.reader()?.follow(dialog, held);
                return Ok(Reply::Submitted);
            }
            LeaveDialog { dialog } => {
                self.reader()?.leave(dialog);
                return Ok(Reply::Submitted);
            }
            LoadOlder {
                dialog,
                below,
                limit,
            } => {
                self.reader()?.older(dialog, below, limit)?;
                return Ok(Reply::Submitted);
            }
            CancelAnswer { dialog: id, start } => {
                self.store.cancel_answer(id, start)?;
                return Ok(Reply::Submitted);
            }
        }
        Ok(Reply::Directory(self.directory()?))
    }

    fn reader(&mut self) -> Result<&mut RowReader> {
        let rows = self.rows.as_mut().context("Turn rows on first")?;
        Ok(&mut rows.reader)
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
                    let result = self.dispatch(op).map_err(|e| e.to_string());
                    self.send_rows(&mut socket).await?;
                    socket.write(Frame::<Event>::Result(result)).await?;
                }
                changed = directory.changed(), if self.watching => {
                    changed?;
                    socket.write(Frame::<Event>::Directory(self.directory()?)).await?;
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
    use meissa_core::Connection;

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
        let Reply::Selected(id) = session.dispatch(Interaction::CreateDialog("writer".into()))?
        else {
            anyhow::bail!("Expected a selected dialog");
        };
        let before = *store.subscribe().borrow();
        for method in [
            "directory.get",
            "auth_profiles.refresh_all",
            "directory.subscribe",
        ] {
            session.dispatch(Interaction::from_call(method, Default::default())?)?;
        }
        assert!(store.journal().since(before)?.is_empty());
        let Reply::Queued(message) = session.dispatch(Interaction::Send(id, "hello".into()))?
        else {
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
            let Reply::Selected(id) =
                client.dispatch(Interaction::CreateDialog("writer".into()))?
            else {
                anyhow::bail!("Expected a selected dialog");
            };
            Ok(id)
        };
        let a = create()?;
        let b = create()?;
        for i in 0..260 {
            client.dispatch(Interaction::Send(a, i.to_string()))?;
        }
        client.dispatch(Interaction::Send(b, "private to B".into()))?;
        let boundary = *store.subscribe().borrow();
        client.dispatch(Interaction::Send(a, "later".into()))?;
        assert_eq!(store.journal().dialog_page(a, 0, boundary, 500)?.len(), 261);
        assert!(client.dispatch(Interaction::History(Uuid::nil())).is_err());
        assert!(
            client
                .dispatch(Interaction::History(Uuid::new_v4()))
                .is_err()
        );
        let Reply::History(items) = client.dispatch(Interaction::History(a))? else {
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

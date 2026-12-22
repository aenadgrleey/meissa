//! One local peer, with its own journal cursor and live subscription.
use anyhow::{Context, Result, ensure};
use dialog_orchestrator::{
    AgentRegistry, DialogStore, Envelope, Event, ProviderAvailability, ProviderConfig,
    ProviderRegistry, Segment,
};
use dialog_orchestrator::{Approval, ExecRegistration, Recipient};
use meissa_core::ExecPrompt;
use meissa_core::{Connection, Directory, Frame, ProviderInfo, Registration, Reply, Request};
use tokio::sync::mpsc;
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

pub struct Session {
    store: DialogStore,
    agents: AgentRegistry,
    providers: ProviderRegistry,
    changes: watch::Receiver<i64>,
    live: broadcast::Receiver<Envelope>,
    seen: i64,
    recipient: Recipient,
    registration: Option<ExecRegistration>,
    pending: Option<Approval>,
    prompts: mpsc::Sender<Approval>,
    requests: Option<mpsc::Receiver<Approval>>,
}

impl Session {
    pub fn new(store: DialogStore) -> Self {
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
            seen,
            recipient: Recipient::Remote(Uuid::new_v4()),
            store,
        }
    }

    pub fn has_agents(&self) -> Result<bool> {
        Ok(!self.agents.list()?.is_empty())
    }

    fn register(&self, registration: Registration) -> Result<Reply> {
        match registration {
            Registration::Claude { name, binary, home } => {
                self.providers
                    .add(&name, ProviderConfig::Claude { binary, home })?;
                Ok(Reply::ProviderAdded(name))
            }
            Registration::OpenAi { name, account } => {
                self.providers
                    .add(&name, ProviderConfig::OpenAi { account })?;
                Ok(Reply::ProviderAdded(name))
            }
            Registration::Agent {
                name,
                provider,
                instructions,
            } => {
                self.providers.get(&provider)?;
                self.agents.add(&name, &provider, &instructions)?;
                Ok(Reply::AgentAdded(name))
            }
        }
    }

    fn directory(&self) -> Result<Directory> {
        let mut availability = ProviderAvailability::default();
        let mut dialogs = Vec::new();
        let through = *self.changes.borrow();
        let mut after = 0;
        while after < through {
            let page = self.store.page(after, through, 256)?;
            ensure!(!page.is_empty(), "Missing journal records");
            for record in page {
                after = record.seq;
                if record.envelope.for_publication(self.recipient).is_none() {
                    continue;
                }
                availability.apply(&record.envelope.event);
                if let Event::Created(segment) = record.envelope.event {
                    dialogs.push((record.envelope.dialog, segment));
                }
            }
        }
        let mut providers = Vec::new();
        for name in self.providers.list()? {
            let config = self.providers.get(&name)?;
            providers.push(ProviderInfo {
                paused: availability.get(&name).cloned(),
                openai: matches!(config, ProviderConfig::OpenAi { .. }),
                account: match config {
                    ProviderConfig::OpenAi { account } => account,
                    _ => None,
                },
                name,
            });
        }
        Ok(Directory {
            providers,
            agents: self.agents.list()?,
            dialogs,
        })
    }

    fn execute(&mut self, request: Request) -> Result<Reply> {
        let segment = |agent| Segment {
            id: Uuid::new_v4(),
            agent,
        };
        let (id, event) = match request {
            Request::Register(registration) => return self.register(registration),
            Request::List => return Ok(Reply::Directory(self.directory()?)),
            Request::NewDialog(agent) => {
                let id = Uuid::new_v4();
                self.store.append(id, Event::Created(segment(agent)))?;
                return Ok(Reply::Selected(id));
            }
            Request::WithHistory(agent, turns) => {
                let id = Uuid::new_v4();
                let context = turns
                    .into_iter()
                    .map(|turn| (turn.user, turn.assistant))
                    .collect::<Vec<_>>();
                self.store
                    .create_with_context(id, segment(agent), &context)?;
                return Ok(Reply::Selected(id));
            }
            Request::SelectDialog(id) => {
                ensure!(self.store.has_dialog(id)?, "Unknown dialog");
                return Ok(Reply::Selected(id));
            }
            Request::History(id) => {
                let through = *self.changes.borrow();
                let mut after = 0;
                let mut events = Vec::new();
                loop {
                    let page = self.store.dialog_page(id, after, through, 256)?;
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
            Request::SendExec(id, text, cwd) => {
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
            Request::DecideExec(id, allow) => {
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
            Request::Send(id, text) => {
                let message = Uuid::new_v4();
                self.store.append(id, Event::Message(message, text))?;
                return Ok(Reply::Queued(message));
            }
            Request::SwitchAgent(id, agent) => {
                self.store.append(id, Event::Switch(segment(agent)))?;
                return Ok(Reply::SwitchQueued);
            }
            Request::CancelAnswer(id, start) => {
                self.store.cancel_answer(id, start)?;
                return Ok(Reply::Submitted);
            }
            Request::Cancel(id) => (id, Event::Cancel),
            Request::Retry(id) => (id, Event::Retry),
            Request::ResumeProvider(name) => (Uuid::nil(), Event::ResumeProvider(name)),
        };
        self.store.append(id, event)?;
        Ok(Reply::Submitted)
    }

    pub async fn serve(mut self, mut socket: Connection) -> Result<()> {
        let mut prompts = self.requests.take().unwrap();
        socket
            .write(&Frame::<Event>::Ready {
                has_agents: self.has_agents()?,
            })
            .await?;
        loop {
            tokio::select! {
                command = socket.read::<Request>() => {
                    let Some(op) = command? else { return Ok(()) };
                    let result = self.execute(op).map_err(|e| e.to_string());
                    socket.write(&Frame::<Event>::Result(result)).await?;
                }
                Some(prompt) = prompts.recv() => {
                    self.read_pending(&mut socket).await?;
                    let request = ExecPrompt {
                        call_id: prompt.id, cwd: prompt.cwd.clone(), argv: prompt.argv.clone()
                    };
                    self.pending = Some(prompt);
                    socket.write(&Frame::<Event>::Approval(request)).await?;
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

    async fn read_pending(&mut self, socket: &mut Connection) -> Result<()> {
        let through = *self.changes.borrow_and_update();
        while self.seen < through {
            let page = self.store.page(self.seen, through, 256)?;
            ensure!(!page.is_empty(), "Missing journal records");
            for record in page {
                publish(socket, self.recipient, record.envelope).await?;
                self.seen = record.seq;
            }
        }
        Ok(())
    }

    async fn wait(&mut self) -> Result<Option<Envelope>> {
        if *self.changes.borrow() > self.seen {
            return Ok(None);
        }
        tokio::select! {
            result = self.changes.changed() => { result?; Ok(None) }
            event = self.live.recv() => match event {
                Ok(delta) => Ok(Some(delta)),
                Err(broadcast::error::RecvError::Lagged(_)) => Ok(None),
                Err(e) => Err(e.into()),
            }
        }
    }
}

async fn publish(socket: &mut Connection, recipient: Recipient, event: Envelope) -> Result<()> {
    if let Some(publication) = event.for_publication(recipient) {
        socket.write(&Frame::Event(publication)).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn paging_preserves_unread_records_and_isolates_dialog_history() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = DialogStore::open(&fixture.path().join("pages.db"))?;
        let mut client = Session::new(store.clone());
        client
            .providers
            .add("local", ProviderConfig::OpenAi { account: None })?;
        client.agents.add("writer", "local", "")?;
        let mut create = || -> Result<Uuid> {
            let Reply::Selected(id) = client.execute(Request::NewDialog("writer".into()))? else {
                anyhow::bail!("Expected a selected dialog");
            };
            Ok(id)
        };
        let a = create()?;
        let b = create()?;
        for i in 0..260 {
            client.execute(Request::Send(a, i.to_string()))?;
        }
        client.execute(Request::Send(b, "private to B".into()))?;
        let boundary = *store.subscribe().borrow();
        client.execute(Request::Send(a, "later".into()))?;
        assert_eq!(store.dialog_page(a, 0, boundary, 500)?.len(), 261);
        assert!(client.execute(Request::SelectDialog(Uuid::nil())).is_err());
        assert!(
            client
                .execute(Request::SelectDialog(Uuid::new_v4()))
                .is_err()
        );
        let Reply::History(items) = client.execute(Request::History(a))? else {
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
            Ok((Connection::new(a)?, Connection::new(b)?))
        };
        let (mut broken, reader) = pair()?;
        drop(reader);
        assert!(client.read_pending(&mut broken).await.is_err());
        assert_eq!(client.seen, 0);
        let (mut sender, mut reader) = pair()?;
        let expected = store.since(0)?;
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

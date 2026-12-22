//! Trusted, in-process adapter for the lab. Each Remote has its own subscriptions.
use anyhow::{Result, ensure};
use dialog_orchestrator::{
    AgentRegistry, DialogStore, Envelope, Event, ProviderAvailability, ProviderConfig,
    ProviderRegistry, Segment,
};
use meissa_interactive::{Change, Client, Directory, Effect, ProviderInfo, Registration, history};
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

pub struct LocalClient {
    store: DialogStore,
    agents: AgentRegistry,
    providers: ProviderRegistry,
    changes: watch::Receiver<i64>,
    live: broadcast::Receiver<Envelope>,
    seen: i64,
}

impl LocalClient {
    pub fn new(store: DialogStore) -> Self {
        let mut changes = store.subscribe();
        let seen = *changes.borrow_and_update();
        Self {
            agents: AgentRegistry::open(store.clone()),
            providers: ProviderRegistry::open(store.clone()),
            changes,
            live: store.live(),
            seen,
            store,
        }
    }

    pub fn has_agents(&self) -> Result<bool> {
        Ok(!self.agents.list()?.is_empty())
    }

    fn register(&self, registration: Registration) -> Result<Change> {
        match registration {
            Registration::Claude { name, binary, home } => {
                self.providers
                    .add(&name, ProviderConfig::Claude { binary, home })?;
                Ok(Change::ProviderAdded(name))
            }
            Registration::OpenAi { name, account } => {
                self.providers
                    .add(&name, ProviderConfig::OpenAi { account })?;
                Ok(Change::ProviderAdded(name))
            }
            Registration::Agent {
                name,
                provider,
                instructions,
            } => {
                self.providers.get(&provider)?;
                self.agents.add(&name, &provider, &instructions)?;
                Ok(Change::AgentAdded(name))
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
}

impl Client for LocalClient {
    fn execute(&self, effect: Effect) -> Result<Change> {
        let segment = |agent| Segment {
            id: Uuid::new_v4(),
            agent,
        };
        let (id, event) = match effect {
            Effect::Register(registration) => return self.register(registration),
            Effect::List => return Ok(Change::Directory(self.directory()?)),
            Effect::NewDialog(agent) => {
                let id = Uuid::new_v4();
                self.store.append(id, Event::Created(segment(agent)))?;
                return Ok(Change::Selected(id));
            }
            Effect::SelectDialog(id) => {
                ensure!(self.store.has_dialog(id)?, "Unknown dialog");
                return Ok(Change::Selected(id));
            }
            Effect::History(id) => {
                let through = *self.changes.borrow();
                let mut after = 0;
                let mut events = Vec::new();
                loop {
                    let page = self.store.dialog_page(id, after, through, 256)?;
                    let Some(last) = page.last() else { break };
                    after = last.seq;
                    events.extend(page.into_iter().map(|r| r.envelope.event));
                    if after == through {
                        break;
                    }
                }
                return Ok(Change::History(history(events)));
            }
            Effect::Send(id, text) => {
                let seq = self
                    .store
                    .append(id, Event::Message(Uuid::new_v4(), text))?;
                return Ok(Change::Queued(seq));
            }
            Effect::SwitchAgent(id, agent) => {
                self.store.append(id, Event::Switch(segment(agent)))?;
                return Ok(Change::SwitchQueued);
            }
            Effect::Cancel(id) => (id, Event::Cancel),
            Effect::Retry(id) => (id, Event::Retry),
            Effect::ResumeProvider(name) => (Uuid::nil(), Event::ResumeProvider(name)),
        };
        self.store.append(id, event)?;
        Ok(Change::Submitted)
    }

    fn read_pending(&mut self, mut apply: impl FnMut(Envelope) -> Result<()>) -> Result<()> {
        let through = *self.changes.borrow_and_update();
        while self.seen < through {
            let page = self.store.page(self.seen, through, 256)?;
            ensure!(!page.is_empty(), "Missing journal records");
            for record in page {
                apply(record.envelope)?;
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
            result = self.changes.changed() => {result?; Ok(None)}
            event = self.live.recv() => match event {
                Ok(delta) => Ok(Some(delta)),
                Err(broadcast::error::RecvError::Lagged(_)) => Ok(None),
                Err(e) => Err(e.into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paging_preserves_unread_records_and_isolates_dialog_history() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let store = DialogStore::open(&fixture.path().join("pages.db"))?;
        let mut client = LocalClient::new(store.clone());
        client
            .providers
            .add("local", ProviderConfig::OpenAi { account: None })?;
        client.agents.add("writer", "local", "")?;
        let create = || -> Result<Uuid> {
            let Change::Selected(id) = client.execute(Effect::NewDialog("writer".into()))? else {
                anyhow::bail!("Expected a selected dialog");
            };
            Ok(id)
        };
        let a = create()?;
        let b = create()?;
        for i in 0..260 {
            client.execute(Effect::Send(a, i.to_string()))?;
        }
        client.execute(Effect::Send(b, "private to B".into()))?;
        let boundary = *store.subscribe().borrow();
        client.execute(Effect::Send(a, "later".into()))?;
        assert_eq!(store.dialog_page(a, 0, boundary, 500)?.len(), 261);
        assert!(client.execute(Effect::SelectDialog(Uuid::nil())).is_err());
        assert!(
            client
                .execute(Effect::SelectDialog(Uuid::new_v4()))
                .is_err()
        );
        let Change::History(items) = client.execute(Effect::History(a))? else {
            anyhow::bail!("Expected history");
        };
        assert_eq!(items.len(), 262);
        assert!(matches!(items.last(), Some(Event::Message(_, t)) if t=="later"));
        assert!(
            !items
                .iter()
                .any(|e| matches!(e,Event::Message(_,t) if t=="private to B"))
        );

        let mut accepted = 0;
        assert!(
            client
                .read_pending(|_| {
                    ensure!(accepted < 256, "Interrupted reader");
                    accepted += 1;
                    Ok(())
                })
                .is_err()
        );
        let mut remaining = Vec::new();
        client.read_pending(|record| {
            remaining.push(record.id);
            Ok(())
        })?;
        assert_eq!(accepted, 256);
        assert_eq!(
            remaining,
            store
                .since(256)?
                .into_iter()
                .map(|r| r.envelope.id)
                .collect::<Vec<_>>()
        );
        Ok(())
    }
}

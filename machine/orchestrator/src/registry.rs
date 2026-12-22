use crate::store::MachineStore;
use anyhow::{Context, Result, ensure};
use dialog_segment::Provider;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ProviderConfig {
    Claude {
        binary: PathBuf,
        home: PathBuf,
    },
    #[serde(alias = "WebSocket")]
    OpenAi {
        #[serde(alias = "profile")]
        account: Option<String>,
    },
    #[cfg(test)]
    Fixture(u16),
}
impl ProviderConfig {
    fn instantiate(self) -> Arc<dyn Provider> {
        match self {
            Self::Claude { binary, home } => Arc::new(segment_claude::Provider {
                binary: binary.into_os_string(),
                home,
            }),
            Self::OpenAi { account } => Arc::new(segment_openai::Provider::new(
                segment_openai::DEFAULT_MODEL,
                account,
            )),
            #[cfg(test)]
            Self::Fixture(port) => Arc::new(segment_openai::Provider::loopback(port)),
        }
    }
}

type Instances = HashMap<String, Arc<dyn Provider>>;

#[derive(Clone)]
pub struct ProviderRegistry {
    store: MachineStore,
    instances: Arc<Mutex<Instances>>,
}
#[derive(Clone)]
pub struct AgentRegistry(MachineStore);
pub struct Agent {
    pub provider: String,
    pub instructions: String,
}

fn valid(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)),
        "Use a name containing letters, digits, dot, underscore or hyphen"
    );
    Ok(())
}
impl ProviderRegistry {
    pub fn open(store: MachineStore) -> Self {
        Self {
            store,
            instances: Default::default(),
        }
    }
    pub fn add(&self, id: &str, p: ProviderConfig) -> Result<()> {
        valid(id)?;
        self.store.db().execute(
            "INSERT INTO providers VALUES(?,?)",
            params![id, serde_json::to_string(&p)?],
        )?;
        Ok(())
    }
    pub fn get(&self, id: &str) -> Result<ProviderConfig> {
        let config: String = self
            .store
            .db()
            .query_row("SELECT config FROM providers WHERE id=?", [id], |r| {
                r.get(0)
            })
            .context("Unknown provider")?;
        // Older databases stored the default OpenAI registration as a unit variant.
        if config == r#""OpenAi""# {
            return Ok(ProviderConfig::OpenAi { account: None });
        }
        Ok(serde_json::from_str(&config)?)
    }
    // Registrations are insert-only, so cached instances never need invalidation.
    pub(crate) fn instance(&self, id: &str) -> Result<Arc<dyn Provider>> {
        let mut instances = self.instances.lock().unwrap();
        if let Some(instance) = instances.get(id) {
            return Ok(instance.clone());
        }
        let instance = self.get(id)?.instantiate();
        instances.insert(id.to_owned(), instance.clone());
        Ok(instance)
    }
    pub fn list(&self) -> Result<Vec<String>> {
        let db = self.store.db();
        let mut q = db.prepare("SELECT id FROM providers ORDER BY id")?;
        Ok(q.query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
}
impl AgentRegistry {
    /// Explicitly notify selected peer Machines that an agent configuration changed.
    /// No registration details or provider credentials are copied.
    pub fn announce_change(
        &self,
        agent: &str,
        machines: &[crate::MachineId],
    ) -> Result<crate::EventId> {
        use crate::{Event, Recipient, Recipients, store::Entry};
        use uuid::Uuid;
        self.get(agent)?;
        ensure!(
            !machines.contains(&self.0.machine_id()),
            "Expected another Machine"
        );
        let recipients =
            Recipients::Only(machines.iter().copied().map(Recipient::Machine).collect());
        let (_, event_id) = self.0.commit(
            Uuid::nil(),
            Entry {
                recipients,
                ..Event::AgentConfigurationChanged {
                    agent: agent.into(),
                }
                .into()
            },
        )?;
        Ok(event_id)
    }

    pub fn open(store: MachineStore) -> Self {
        Self(store)
    }
    pub fn add(&self, id: &str, provider: &str, instructions: &str) -> Result<()> {
        valid(id)?;
        self.0.db().execute(
            "INSERT INTO agents VALUES(?,?,?)",
            params![id, provider, instructions],
        )?;
        Ok(())
    }
    pub fn get(&self, id: &str) -> Result<Agent> {
        self.0
            .db()
            .query_row(
                "SELECT provider,instructions FROM agents WHERE id=?",
                [id],
                |r| {
                    Ok(Agent {
                        provider: r.get(0)?,
                        instructions: r.get(1)?,
                    })
                },
            )
            .context("Unknown agent")
    }
    pub fn list(&self) -> Result<Vec<(String, String)>> {
        let db = self.0.db();
        let mut q = db.prepare("SELECT id,provider FROM agents ORDER BY id")?;
        Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }
}

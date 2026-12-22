use crate::{
    AuthAccess, AuthProfileEvent, AuthProvider, Event, LocalAuth,
    store::{MachineStore, profiles},
};
use anyhow::{Context, Result, ensure};
use dialog_events::{AgentSettings, Setting};
use dialog_segment::Provider;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

pub type ProviderConfig = AuthProfile;
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthProfile {
    Claude {
        binary: PathBuf,
        home: PathBuf,
        #[serde(default)]
        anthropic_profile_name: Option<String>,
    },
    #[serde(alias = "WebSocket")]
    OpenAi {
        #[serde(alias = "profile")]
        account: Option<String>,
    },
    OpenAiApiKey {
        key_name: String,
    },
    #[cfg(test)]
    Fixture(u16),
}
impl AuthProfile {
    pub(crate) fn decode(config: &str) -> Result<Self> {
        if config == r#""OpenAi""# {
            return Ok(Self::OpenAi { account: None });
        }
        Ok(serde_json::from_str(config)?)
    }
    pub(crate) fn load(db: &rusqlite::Connection, id: &str) -> Result<Self> {
        let config: String = db
            .query_row("SELECT config FROM providers WHERE id=?", [id], |r| {
                r.get(0)
            })
            .context("Unknown auth profile")?;
        Self::decode(&config)
    }
    fn instantiate(
        self,
        auth: Arc<dyn AuthProvider>,
        store: MachineStore,
        id: String,
        generation: i64,
    ) -> Arc<dyn Provider> {
        match self {
            Self::Claude {
                binary,
                home,
                anthropic_profile_name,
            } => Arc::new(segment_claude::Provider {
                binary: binary.into_os_string(),
                home,
                anthropic_profile_name,
            }),
            Self::OpenAi { .. } | Self::OpenAiApiKey { .. } => {
                Arc::new(segment_openai::Provider::managed(
                    segment_openai::DEFAULT_MODEL.into(),
                    move || match auth.access(&self)? {
                        Some(AuthAccess::ChatGpt(value)) => Ok(value.into()),
                        Some(AuthAccess::OpenAiApiKey(key)) => {
                            Ok(segment_openai::Access::Platform(key))
                        }
                        _ => anyhow::bail!("Sign in required"),
                    },
                    move || {
                        store.projections().auth_profile(&id).is_ok_and(|s| {
                            s.is_some_and(|s| s.generation == generation && !profiles::stopped(&s))
                        })
                    },
                ))
            }
            #[cfg(test)]
            Self::Fixture(port) => Arc::new(segment_openai::Provider::loopback(port)),
        }
    }
}

type Instances = HashMap<String, (i64, Arc<dyn Provider>)>;

#[derive(Clone)]
pub struct ProviderRegistry {
    store: MachineStore,
    pub(crate) auth: Arc<dyn AuthProvider>,
    instances: Arc<Mutex<Instances>>,
}
#[derive(Clone)]
pub struct AgentRegistry(MachineStore);
pub struct Agent {
    pub auth_profile_id: String,
    pub instructions: String,
    pub model: Option<String>,
    pub(crate) revision: i64,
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
            auth: Arc::new(LocalAuth),
            instances: Default::default(),
        }
    }
    pub fn add(&self, name: &str, profile: AuthProfile) -> Result<()> {
        valid(name)?;
        match &profile {
            AuthProfile::OpenAiApiKey { key_name } => ensure!(
                !key_name.is_empty()
                    && key_name.len() <= 48
                    && key_name
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'),
                "Use the environment variable suffix, e.g. WORK"
            ),
            AuthProfile::OpenAi {
                account: Some(label),
            } => meissa_openai_auth::validate_label(label)?,
            _ => {}
        }
        self.store.add_profile(name, profile)
    }
    pub fn id(&self, name: &str) -> Result<String> {
        profiles::resolve(&self.store.db(), name)
    }
    pub fn rename(&self, name: &str, new: &str) -> Result<()> {
        valid(new)?;
        self.store.commit(
            Uuid::nil(),
            Event::AuthProfile(AuthProfileEvent::Renamed {
                profile_id: self.id(name)?,
                name: new.into(),
            })
            .into(),
        )?;
        Ok(())
    }
    pub fn delete(&self, name: &str) -> Result<()> {
        let profile_id = self.id(name)?;
        ensure!(
            !self.store.refreshing(&profile_id),
            "Profile operation in progress"
        );
        self.store.commit(
            Uuid::nil(),
            Event::AuthProfile(AuthProfileEvent::Deleted { profile_id }).into(),
        )?;
        Ok(())
    }
    pub fn get(&self, name: &str) -> Result<AuthProfile> {
        let id = self.id(name)?;
        self.by_id(&id)
    }
    pub(crate) fn by_id(&self, id: &str) -> Result<AuthProfile> {
        let db = self.store.db();
        ensure!(profiles::read(&db, id)?.is_some(), "Missing auth profile");
        AuthProfile::load(&db, id)
    }
    pub(crate) fn instance(&self, id: &str) -> Result<Arc<dyn Provider>> {
        let state = self
            .store
            .projections()
            .auth_profile(id)?
            .context("Missing auth profile")?;
        let mut instances = self.instances.lock().unwrap();
        if let Some((generation, instance)) = instances.get(id)
            && *generation == state.generation
        {
            return Ok(instance.clone());
        }
        let instance = self.by_id(id)?.instantiate(
            self.auth.clone(),
            self.store.clone(),
            id.into(),
            state.generation,
        );
        instances.insert(id.into(), (state.generation, instance.clone()));
        Ok(instance)
    }
    pub fn list(&self) -> Result<Vec<String>> {
        Ok(self
            .store
            .projections()
            .auth_profiles()?
            .into_iter()
            .map(|s| s.name)
            .collect())
    }
}
fn field(db: &rusqlite::Connection, setting: Setting) -> Result<(&'static str, Option<String>)> {
    Ok(match setting {
        Setting::Profile(name) => ("profile_id", Some(profiles::resolve(db, &name)?)),
        Setting::Model(model) => {
            if let Some(value) = &model {
                ensure!(
                    !value.is_empty()
                        && value.len() <= 256
                        && !value.starts_with('-')
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-:/[]".contains(&b)),
                    "Invalid model name"
                );
            }
            ("model", model)
        }
        Setting::Instructions(text) => ("instructions", Some(text)),
    })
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
        let db = self.0.db();
        let provider = profiles::resolve(&db, provider)?;
        db.execute(
            "INSERT INTO agents(id,provider,instructions) VALUES(?,?,?)",
            params![id, provider, instructions],
        )?;
        self.0.directory_changed();
        Ok(())
    }
    fn set_profile(&self, agent: &str, name: &str) -> Result<()> {
        let mut db = self.0.db();
        let db = db.transaction()?;
        let id = profiles::resolve(&db, name)?;
        ensure!(
            db.execute(
                "UPDATE agents SET provider=? WHERE id=?",
                params![id, agent]
            )? == 1,
            "Unknown agent"
        );
        // A new default never redirects an existing segment. Explicit rebinding
        // also repairs dangling references left by profile deletion.
        db.execute(
            "UPDATE segment_bindings SET profile_id=?,revision=revision+1 WHERE agent=? AND NOT EXISTS
            (SELECT 1 FROM auth_profiles WHERE id=segment_bindings.profile_id)",
            params![id, agent],
        )?;
        db.commit()?;
        self.0.directory_changed();
        Ok(())
    }

    pub fn configure(&self, agent: &str, setting: Setting) -> Result<()> {
        if let Setting::Profile(name) = setting {
            return self.set_profile(agent, &name);
        }
        let db = self.0.db();
        let (column, value) = field(&db, setting)?;
        ensure!(
            db.execute(
                &format!("UPDATE agents SET {column}=? WHERE id=?"),
                params![value, agent]
            )? == 1,
            "Unknown agent"
        );
        self.0.directory_changed();
        Ok(())
    }

    pub fn configure_segment(&self, dialog: Uuid, setting: Setting) -> Result<()> {
        let mut db = self.0.db();
        let tx = db.transaction()?;
        let (segment, busy): (String, bool) = tx.query_row(
            "SELECT json_extract(state,'$.segment.id'),
             json_extract(state,'$.flight') IS NOT NULL OR (has_work AND NOT json_extract(state,'$.blocked'))
             FROM dialog_states WHERE dialog=?",
             [dialog.to_string()], |row| Ok((row.get(0)?, row.get(1)?))
        ).context("Unknown dialog")?;
        ensure!(
            !busy,
            "Wait for the current request to finish before changing segment settings"
        );
        let (column, value) = field(&tx, setting)?;
        ensure!(
            tx.execute(
                &format!(
                    "UPDATE segment_bindings SET {column}=?,revision=revision+1
            WHERE dialog=? AND segment=? AND {column} IS NOT ?1"
                ),
                params![value, dialog.to_string(), segment]
            )? == 1
                || tx
                    .prepare("SELECT 1 FROM segment_bindings WHERE dialog=? AND segment=?")?
                    .exists([dialog.to_string(), segment])?,
            "Missing segment binding"
        );
        tx.commit()?;
        self.0.directory_changed();
        Ok(())
    }

    pub fn settings(&self) -> Result<std::collections::BTreeMap<String, AgentSettings>> {
        let db = self.0.db();
        let mut query = db.prepare("SELECT a.id, json_extract(p.state,'$.name'),a.model,a.instructions FROM agents a LEFT JOIN auth_profiles p ON p.id=a.provider")?;
        Ok(query
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    AgentSettings {
                        profile: r.get(1)?,
                        model: r.get(2)?,
                        instructions: r.get(3)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn active_segments(&self) -> Result<HashMap<Uuid, (crate::Segment, AgentSettings)>> {
        let db = self.0.db();
        let mut query = db.prepare(
            "SELECT b.dialog,b.segment,b.agent,json_extract(p.state,'$.name'),b.model,b.instructions
             FROM dialog_states d JOIN segment_bindings b
             ON b.dialog=d.dialog AND b.segment=json_extract(d.state,'$.segment.id')
             LEFT JOIN auth_profiles p ON p.id=b.profile_id")?;
        let mut rows = query.query([])?;
        let mut result = HashMap::new();
        while let Some(row) = rows.next()? {
            let dialog = row.get::<_, String>(0)?.parse()?;
            let segment = crate::Segment {
                id: row.get::<_, String>(1)?.parse()?,
                agent: row.get(2)?,
            };
            let settings = AgentSettings {
                profile: row.get(3)?,
                model: row.get(4)?,
                instructions: row.get(5)?,
            };
            result.insert(dialog, (segment, settings));
        }
        Ok(result)
    }

    pub(crate) fn segment(&self, dialog: Uuid, segment: Uuid) -> Result<Agent> {
        self.0
            .db()
            .query_row(
                "SELECT profile_id,instructions,model,revision FROM segment_bindings WHERE dialog=? AND segment=?",
                [dialog.to_string(), segment.to_string()],
                |r| {
                    Ok(Agent {
                        auth_profile_id: r.get(0)?,
                        instructions: r.get(1)?,
                        model: r.get(2)?,
                        revision: r.get(3)?,
                    })
                },
            )
            .context("Unknown segment binding")
    }
    pub fn get(&self, id: &str) -> Result<Agent> {
        self.0
            .db()
            .query_row(
                "SELECT provider,instructions,model,0 FROM agents WHERE id=?",
                [id],
                |r| {
                    Ok(Agent {
                        auth_profile_id: r.get(0)?,
                        instructions: r.get(1)?,
                        model: r.get(2)?,
                        revision: r.get(3)?,
                    })
                },
            )
            .context("Unknown agent")
    }
    pub fn list(&self) -> Result<Vec<(String, String)>> {
        let db = self.0.db();
        let mut q = db.prepare("SELECT a.id,coalesce(json_extract(p.state,'$.name'),'[missing]') FROM agents a LEFT JOIN auth_profiles p ON p.id=a.provider ORDER BY a.id")?;
        Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }
}

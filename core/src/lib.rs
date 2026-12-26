//! Local operations shared by terminal and programmatic clients.
pub use dialog_events::{AgentSettings, SessionEvent, Setting, Turn, rows};
use dialog_events::{DialogId, ProviderErrorKind, Segment};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};
use uuid::Uuid;
mod actions;
pub mod api;
mod projection;
mod socket;
/// Compatibility name for clients using the original socket vocabulary.
pub use api::Interaction as Request;
pub use api::{Access, Interaction, MachineInput, Reply, describe, describe_group};
pub use projection::{Observer, Projection, Subscription};
pub use socket::{Connection, Frame, MachineClient, ServerConnection, Update, local_pair};

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub enum Registration {
    Codex {
        name: String,
    },
    Claude {
        name: String,
        binary: PathBuf,
        home: PathBuf,
        #[serde(default)]
        anthropic_profile_name: Option<String>,
    },
    OpenAiApiKey {
        name: String,
        key_name: String,
    },
    OpenAi {
        name: String,
        account: Option<String>,
    },
    Agent {
        name: String,
        provider: String,
        instructions: String,
    },
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub enum ProfileCommand {
    Refresh(Option<String>),
    SignIn(String),
    SignOut(String),
    Rename(String, String),
    Delete(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ProviderInfo {
    pub name: String,
    pub openai: bool,
    pub account: Option<String>,
    pub auth: dialog_events::AuthProfileState,
    pub refreshing: bool,
    pub paused: Option<(ProviderErrorKind, Option<i64>)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Directory {
    pub providers: Vec<ProviderInfo>,
    pub agents: Vec<(String, String)>,
    pub agent_settings: BTreeMap<String, AgentSettings>,
    pub segment_settings: BTreeMap<DialogId, AgentSettings>,
    pub dialogs: Vec<(DialogId, Segment)>,
}

#[derive(Serialize, Deserialize)]
pub struct ExecPrompt {
    pub call_id: Uuid,
    pub cwd: PathBuf,
    pub argv: Vec<String>,
}

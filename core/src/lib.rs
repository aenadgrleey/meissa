//! Local operations shared by terminal and programmatic clients.
use dialog_events::{DialogEvent, DialogId, ProviderErrorKind, Segment};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;
mod socket;
pub use socket::{Connection, Frame, MeissaClient, Update};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    pub user: String,
    pub assistant: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Registration {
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

#[derive(Debug, Serialize, Deserialize)]
pub enum ProfileCommand {
    Refresh(Option<String>),
    SignIn(String),
    SignOut(String),
    Rename(String, String),
    Delete(String),
    Bind(String, String),
}

/// Each dialog action has a fixed target before any I/O starts.
#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    Register(Registration),
    Profile(ProfileCommand),
    List,
    NewDialog(String),
    WithHistory(String, Vec<Turn>),
    SelectDialog(DialogId),
    History(DialogId),
    Send(DialogId, String),
    SendExec(DialogId, String, PathBuf),
    DecideExec(Uuid, bool),
    SwitchAgent(DialogId, String),
    Cancel(DialogId),
    CancelAnswer(DialogId, Uuid),
    Retry(DialogId),
    ResumeProvider(String),
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProviderInfo {
    pub name: String,
    pub openai: bool,
    pub account: Option<String>,
    pub auth: dialog_events::AuthProfileState,
    pub refreshing: bool,
    pub paused: Option<(ProviderErrorKind, Option<i64>)>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Directory {
    pub providers: Vec<ProviderInfo>,
    pub agents: Vec<(String, String)>,
    pub dialogs: Vec<(DialogId, Segment)>,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Reply {
    Selected(DialogId),
    ProviderAdded(String),
    AgentAdded(String),
    Directory(Directory),
    History(Vec<DialogEvent>),
    Queued(Uuid),
    SwitchQueued,
    Submitted,
}

#[derive(Serialize, Deserialize)]
pub struct ExecPrompt {
    pub call_id: Uuid,
    pub cwd: PathBuf,
    pub argv: Vec<String>,
}

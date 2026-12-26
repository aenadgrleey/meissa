//! Local operations shared by terminal and programmatic clients.
pub use dialog_events::{AgentSettings, Setting, Turn, rows};
use dialog_events::{DialogId, Segment, rows::Profile};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};
use uuid::Uuid;
pub mod api;
mod projection;
mod socket;
/// Compatibility name for clients using the original socket vocabulary.
pub use api::Interaction as Request;
pub use api::{Access, Handler, Interaction, Reply, describe, describe_group};
pub use projection::{Observer, Projection, Subscription};
pub use socket::{Connection, Frame, MachineClient, ServerConnection, Update, local_pair};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Directory {
    pub providers: Vec<Profile>,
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

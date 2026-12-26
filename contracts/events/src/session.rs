//! Owner-only commands. A handler can produce its own durable domain events.
use crate::{
    DialogId, Event,
    rows::{Held, Key, Known},
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    pub user: String,
    pub assistant: String,
}

// These commands all have the same lifetime and recipient. Grouping by
// service keeps SessionEvent flat for the host's exhaustive match.
macro_rules! session_events {
    ($($service:ident => $default:ident { $(
        $(#[$attr:meta])* $event:ident $({ $($fields:tt)* })?,
    )* })*) => {
        #[derive(Debug, Event)]
        #[export_interactions(session_interactions)]
        pub enum SessionEvent {
            $($(
                #[kind(command)]
                #[scope(owner_machine)]
                #[retention(ephemeral)]
                #[service($service)]
                #[default_reply($default)]
                $(#[$attr])*
                $event $({ $($fields)* })?,
            )*)*
        }
    };
}

session_events! {
    AuthProfiles => ProviderAdded {
        /// Register a new ChatGPT profile with its own login. Sign in separately.
        #[interaction]
        #[wire(Register(Registration::Codex { name }))]
        AddCodex { name: String },
        /// Register an OpenAI profile using an existing credential label or the default label.
        #[interaction]
        #[method(add_openai)]
        #[wire(Register(Registration::OpenAi { name, account }))]
        AddOpenAi {
            name: String,
            account: Option<String>,
        },
        /// Register an OpenAI API key profile using the suffix of a Machine environment variable.
        #[interaction]
        #[wire(Register(Registration::OpenAiApiKey { name, key_name }))]
        AddApiKey { name: String, key_name: String },
        /// Register a Claude Code profile with its executable, configuration directory and optional Anthropic profile name.
        #[interaction]
        #[wire(Register(Registration::Claude { name, binary, home, anthropic_profile_name }))]
        AddClaude {
            name: String,
            binary: PathBuf,
            home: PathBuf,
            anthropic_profile_name: Option<String>,
        },
    }
    Agents => AgentAdded {
        /// Create an agent with a default profile and instructions for new segments.
        #[interaction]
        #[method(add)]
        #[wire(Register(Registration::Agent { name, provider, instructions }))]
        AddAgent {
            name: String,
            provider: String,
            instructions: String,
        },
    }
    AuthProfiles => Directory {
        /// Start sign-in for the profile and return the current directory snapshot.
        #[interaction]
        #[wire(Profile(ProfileCommand::SignIn(name)))]
        SignIn { name: String },
        /// Request sign-out for the profile. For an API key, this disables local use without revoking the key.
        #[interaction]
        #[wire(Profile(ProfileCommand::SignOut(name)))]
        SignOut { name: String },
        /// Schedule an authentication and quota check for one profile and return the current directory snapshot.
        #[interaction]
        #[wire(Profile(ProfileCommand::Refresh(Some(name))))]
        Refresh { name: String },
        /// Schedule authentication and quota checks for all eligible profiles.
        /// The returned snapshot can precede completion of the checks.
        #[interaction]
        #[wire(Profile(ProfileCommand::Refresh(None)))]
        RefreshAll,
        /// Rename a profile while preserving its identity, credentials and existing bindings.
        #[interaction]
        #[wire(Profile(ProfileCommand::Rename(name, new_name)))]
        Rename { name: String, new_name: String },
        /// Remove a profile and its aliases from active use. Credentials and dialog history are retained.
        #[interaction]
        #[wire(Profile(ProfileCommand::Delete(name)))]
        Delete { name: String },
    }
    Agents => Directory {
        /// Set the default profile for future segments and repair missing bindings for this agent.
        #[interaction]
        #[method(set_profile)]
        #[wire(ConfigureAgent(agent, Setting::Profile(profile)))]
        SetAgentProfile { agent: String, profile: String },
        /// Set the model for future segments or clear the override to use the provider default.
        #[interaction]
        #[method(set_model)]
        #[wire(ConfigureAgent(agent, Setting::Model(model)))]
        SetAgentModel {
            agent: String,
            model: Option<String>,
        },
        /// Replace the agent's default instructions for future segments.
        #[interaction]
        #[method(set_instructions)]
        #[wire(ConfigureAgent(agent, Setting::Instructions(instructions)))]
        SetAgentInstructions { agent: String, instructions: String },
    }
    Segments => Directory {
        /// Change the active segment's profile. The new profile receives the dialog context on the next send.
        #[interaction]
        #[method(set_profile)]
        #[wire(ConfigureSegment(dialog, Setting::Profile(profile)))]
        SetSegmentProfile { dialog: DialogId, profile: String },
        /// Set the model for the active segment or clear its model override.
        #[interaction]
        #[method(set_model)]
        #[wire(ConfigureSegment(dialog, Setting::Model(model)))]
        SetSegmentModel {
            dialog: DialogId,
            model: Option<String>,
        },
        /// Replace the instructions for the active segment without changing the agent defaults.
        #[interaction]
        #[method(set_instructions)]
        #[wire(ConfigureSegment(dialog, Setting::Instructions(instructions)))]
        SetSegmentInstructions {
            dialog: DialogId,
            instructions: String,
        },
    }
    Catalog => Submitted {
        /// Start receiving directory updates on this connection. Read the initial snapshot separately.
        #[interaction]
        #[access(Streaming)]
        #[wire(WatchDirectory(true))]
        Subscribe,
        /// Stop receiving directory updates on this connection.
        #[interaction]
        #[wire(WatchDirectory(false))]
        Unsubscribe,
        /// Read the current profiles, agents, dialogs and active segment settings.
        #[interaction]
        #[method(get)]
        #[reply(Directory)]
        List,
    }
    Dialogs => Submitted {
        /// Create a dialog with prior turns as context without submitting them for execution.
        #[interaction]
        #[reply(Selected)]
        WithHistory { agent: String, turns: Vec<Turn> },
        /// Read the stored events visible to this client for the specified dialog.
        #[interaction]
        #[reply(History)]
        History { dialog: DialogId },
        /// Queue a message with local execution enabled and route approval prompts to this connection.
        #[interaction]
        #[reply(Queued)]
        #[access(ExecApproval)]
        SendExec {
            dialog: DialogId,
            text: String,
            cwd: PathBuf,
        },
        /// Approve or deny the pending execution request with the matching call ID on this connection.
        #[interaction]
        #[access(ExecApproval)]
        DecideExec { call: Uuid, allow: bool },
        /// Cancel the answer only if the specified generation is still active.
        #[interaction]
        CancelAnswer { dialog: DialogId, start: Uuid },
    }
    Rows => Submitted {
        /// Receive finished rows on this connection instead of events, starting with the list of dialogs.
        /// Each reply comes after the rows that were ready when it was sent.
        #[interaction]
        #[method(sync)]
        #[access(Rows)]
        SyncRows { known: Option<Known> },
        /// Receive one dialog. Machine sends what changed in the loaded parts and the newest rows.
        #[interaction]
        #[method(follow)]
        #[access(Rows)]
        FollowDialog { dialog: DialogId, held: Option<Held> },
        /// Stop receiving a dialog. The Remote may keep its rows and continue later.
        #[interaction]
        #[method(leave)]
        #[access(Rows)]
        LeaveDialog { dialog: DialogId },
        /// Load older rows of a followed dialog, next to the lower end of a loaded part.
        #[interaction]
        #[method(older)]
        #[access(Rows)]
        LoadOlder { dialog: DialogId, below: Key, limit: u32 },
    }
}

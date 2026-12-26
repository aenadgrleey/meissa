//! Only non-secret facts belong in the Machine journal.
use crate::Timestamp;
use serde::{Deserialize, Serialize};

pub type AuthProfileId = String;

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
pub enum AuthStatus {
    #[default]
    Unknown,
    Authorized,
    SignInRequired,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Account {
    pub id: String,
    pub email: Option<String>,
    pub display_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum LimitSource {
    Provider,
    Rejection,
    #[serde(alias = "Codex")]
    Informational,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct UsageLimit {
    pub source: LimitSource,
    pub id: String,
    pub name: String,
    pub used_percent: u8,
    /// Absolute Unix seconds, as in ProviderErrorKind::UsageLimitReached.
    pub resets_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AuthProfileState {
    pub profile_id: AuthProfileId,
    pub name: String,
    pub status: AuthStatus,
    pub account: Option<Account>,
    pub plan: Option<String>,
    pub limits: Vec<UsageLimit>,
    pub last_checked_at: Option<Timestamp>,
    pub last_attempt_at: Timestamp,
    pub last_error: Option<AuthError>,
    pub limits_available: bool,
    /// Permission to send ordinary requests, when reported by the provider.
    pub usage_allowed: Option<bool>,
    pub signed_out: bool,
    pub generation: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum AuthError {
    CheckFailed,
    SignInFailed,
    SignOutFailed,
}

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub enum AuthProfileEvent {
    Created {
        profile_id: AuthProfileId,
        name: String,
    },
    AliasAdded {
        profile_id: AuthProfileId,
        name: String,
    },
    Renamed {
        profile_id: AuthProfileId,
        name: String,
    },
    // Replay old journals without retaining a path to external credentials.
    CodexHomeSet {
        profile_id: AuthProfileId,
    },
    Deleted {
        profile_id: AuthProfileId,
    },
    SignedIn {
        profile_id: AuthProfileId,
        account: Option<Account>,
        plan: Option<String>,
    },
    SignedOut {
        profile_id: AuthProfileId,
    },
    SignInRequired {
        profile_id: AuthProfileId,
    },
    LimitsChecked {
        profile_id: AuthProfileId,
        account: Option<Account>,
        plan: Option<String>,
        /// None means this authorization method exposes no usage snapshot.
        limits: Option<Vec<UsageLimit>>,
        usage_allowed: Option<bool>,
        started_at: Timestamp,
    },
    CheckFailed {
        profile_id: AuthProfileId,
        error: AuthError,
        started_at: Timestamp,
    },
}

impl AuthProfileEvent {
    pub fn profile_id(&self) -> &str {
        match self {
            Self::Created { profile_id, .. }
            | Self::AliasAdded { profile_id, .. }
            | Self::Renamed { profile_id, .. }
            | Self::CodexHomeSet { profile_id, .. }
            | Self::Deleted { profile_id }
            | Self::SignedIn { profile_id, .. }
            | Self::SignedOut { profile_id }
            | Self::SignInRequired { profile_id }
            | Self::LimitsChecked { profile_id, .. }
            | Self::CheckFailed { profile_id, .. } => profile_id,
        }
    }
}

/// A single edit leaves other fields intact even when two clients edit concurrently.
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub enum Setting {
    Profile(String),
    Model(Option<String>),
    Instructions(String),
}

#[derive(Default, Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentSettings {
    pub profile: Option<String>,
    pub model: Option<String>,
    pub instructions: String,
}

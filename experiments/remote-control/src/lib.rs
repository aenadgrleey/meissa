//! One call shape for two kinds of target. Everything here is a spike with
//! in-memory data. It never opens a real Machine.
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

pub mod machine;
pub mod sdk;
pub mod window;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Machine,
    /// A window name such as `phone`, or one exact window such as `phone#1`.
    Remote(String),
}

/// The whole protocol. Either side can call, and either side can reply.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Frame {
    Call {
        id: u64,
        target: Target,
        method: String,
        args: Value,
    },
    Reply {
        id: u64,
        result: Result<Value, CallError>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Action {
    pub method: String,
    pub description: String,
    pub args: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    UnknownTarget,
    UnknownAction,
    InvalidArgs,
    /// The caller acted on old state. Nothing changed.
    Stale,
    /// The target went away or stayed silent. The action may have run.
    OutcomeUnknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CallError {
    pub code: Code,
    pub message: String,
}

impl CallError {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        let message = message.into();
        Self { code, message }
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CallError {}

pub type CallResult = Result<Value, CallError>;

pub(crate) fn parse<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, CallError> {
    serde_json::from_value(args).map_err(|err| CallError::new(Code::InvalidArgs, err.to_string()))
}

/// Deliberately separate from ~/.meissa.
pub fn socket_path() -> PathBuf {
    std::env::var_os("MEISSA_SPIKE_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("meissa-spike.sock"))
}

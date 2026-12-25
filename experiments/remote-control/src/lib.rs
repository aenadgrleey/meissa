//! One call shape for two kinds of target. Everything here is a spike with
//! in-memory data. It never opens a real Machine.
use anyhow::Result;
use schemars::{JsonSchema, generate::SchemaSettings};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::path::PathBuf;

pub mod exec;
pub mod machine;
pub mod schedule;
pub mod sdk;
pub mod types;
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Action {
    pub method: String,
    pub description: String,
    /// JSON Schema of the arguments.
    pub args: Value,
    /// JSON Schema of the result.
    pub result: Value,
}

impl Action {
    /// Both schemas come from the types the handler uses.
    pub fn new<A: JsonSchema, R: JsonSchema>(method: &str, description: &str) -> Self {
        let schema = SchemaSettings::default().for_serialize().into_generator();
        Self {
            method: method.into(),
            description: description.into(),
            args: schemars::schema_for!(A).to_value(),
            result: schema.into_root_schema_for::<R>().to_value(),
        }
    }
}

/// Describe every variant of an enum tagged with `method` and `args`. Its doc comments become
/// the descriptions. Such an action returns nothing. Read the state to see what it did.
pub(crate) fn catalog_of<A: JsonSchema>() -> Vec<Action> {
    let schema = schemars::schema_for!(A).to_value();
    let variants = schema["oneOf"].as_array().into_iter().flatten();
    variants
        .map(|variant| {
            let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
            let mut args = variant["properties"]["args"].clone();
            if let Some(defs) = schema.get("$defs") {
                args["$defs"] = defs.clone();
            }
            Action {
                method: text(&variant["properties"]["method"]["const"]),
                description: text(&variant["description"]),
                args,
                result: schemars::schema_for!(()).to_value(),
            }
        })
        .collect()
}

/// The name and arguments of a typed action, as a `Call` carries them.
pub(crate) fn split(action: &impl Serialize) -> (String, Value) {
    let mut call = serde_json::to_value(action).expect("An action is plain data");
    let method = call["method"].as_str().unwrap_or_default().to_owned();
    (method, call["args"].take())
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NoArgs {}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    UnknownTarget,
    UnknownAction,
    InvalidArgs,
    /// The caller acted on old state. Nothing changed.
    Stale,
    /// A known tool is disconnected. Nothing ran.
    Unavailable,
    /// Only the user can fix this. Nothing ran.
    NeedsLogin,
    /// The target went away or stayed silent. The action may have run.
    OutcomeUnknown,
}

impl Code {
    pub const ALL: [Self; 7] = [
        Self::UnknownTarget,
        Self::UnknownAction,
        Self::InvalidArgs,
        Self::Stale,
        Self::Unavailable,
        Self::NeedsLogin,
        Self::OutcomeUnknown,
    ];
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

pub(crate) fn parse<T: DeserializeOwned>(args: Value) -> Result<T, CallError> {
    serde_json::from_value(args).map_err(|err| CallError::new(Code::InvalidArgs, err.to_string()))
}

/// Deliberately separate from ~/.meissa.
pub fn socket_path() -> PathBuf {
    std::env::var_os("MEISSA_SPIKE_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("meissa-spike.sock"))
}

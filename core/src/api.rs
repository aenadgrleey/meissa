//! Bind only commands exported by the domain event derives.
use crate::{
    Directory, MachineClient, ProfileCommand, Registration, SessionEvent, Setting, Turn, actions,
};
use anyhow::{Result, bail};
use dialog_events::{
    DialogEvent, DialogId, dialog_interactions,
    rows::{Held, Key, Known},
    session_interactions,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Control,
    Streaming,
    ExecApproval,
    Rows,
}

macro_rules! output {
    () => {
        ()
    };
    ($ty:ty) => {
        $ty
    };
}

macro_rules! decode {
    ($reply:expr, $variant:ident($ty:ty)) => {
        match $reply {
            Reply::$variant(value) => Ok(value),
            _ => bail!(concat!("Expected ", stringify!($variant))),
        }
    };
    ($reply:expr, $variant:ident) => {
        match $reply {
            Reply::$variant => Ok(()),
            _ => bail!(concat!("Expected ", stringify!($variant))),
        }
    };
}

// A method names just the reply variant. Its return type and decoder come
// from the same declaration as the socket reply.
macro_rules! replies {
    ($($variant:ident $(($ty:ty))?,)*) => {
        #[derive(Debug, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
        pub enum Reply {
            $($variant $(($ty))?,)*
        }

        macro_rules! reply_type {
            $(($variant) => { output!($($ty)?) };)*
        }

        #[allow(non_snake_case)]
        mod decode {
            use super::*;
            $(pub(super) fn $variant(reply: Reply) -> Result<reply_type!($variant)> {
                decode!(reply, $variant $(($ty))?)
            })*
        }
    };
}

replies! {
    Selected(DialogId),
    ProviderAdded(String),
    AgentAdded(String),
    Directory(Directory),
    History(Vec<DialogEvent>),
    Queued(Uuid),
    SwitchQueued,
    Submitted,
}

macro_rules! services {
    ($($service:ident $group:ident;)*) => {
        const GROUPS: &[&str] = &[$($service::NAME),*];

        $(
            pub struct $service<'a>(pub(crate) &'a mut MachineClient);
            impl $service<'_> {
                const NAME: &'static str = stringify!($group);

                /// Describe this group's methods locally, without sending a request.
                pub fn describe(&self) -> Value {
                    group_description(Self::NAME)
                }
            }
            impl MachineClient {
                pub fn $group(&mut self) -> $service<'_> { $service(self) }
            }
        )*
    };
}

/// Only Machine materializes the event, including any trusted identifiers.
pub enum MachineInput {
    Dialog(DialogId, DialogEvent),
    Session(SessionEvent),
}

impl MachineClient {
    /// Dropping an in-flight request closes the session. The command may
    /// already have run. Check its effect after reconnecting before retrying.
    pub async fn dispatch(&mut self, interaction: Interaction) -> Result<Reply> {
        self.exchange(interaction).await
    }

    /// Compatibility entry point for existing clients.
    pub async fn request(&mut self, interaction: Interaction) -> Result<Reply> {
        self.dispatch(interaction).await
    }
}

macro_rules! bindings {
    ($([$($variants:tt)*] [$(
        $event:ident $retention:ident $description:literal $access:ident $service:ident.$method:ident($($arg:ident: $ty:ty),*)
            => $variant:ident [$($wire:tt)*] [$build:expr];
    )*])*) => {
        /// Existing grouped encodings stay compatible with older socket clients.
        #[derive(Debug, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
        #[schemars(rename = "Request")]
        pub enum Interaction {
            Register(Registration),
            Profile(ProfileCommand),
            ConfigureAgent(String, Setting),
            ConfigureSegment(DialogId, Setting),
            WatchDirectory(bool),
            $($($variants)*)*
        }

        $($(
            #[allow(non_snake_case)]
            mod $event {
                #[allow(unused_imports)]
                use super::*;
                #[derive(serde::Deserialize, schemars::JsonSchema)]
                #[serde(deny_unknown_fields)]
                #[allow(non_camel_case_types)]
                pub(super) struct $method { $(pub(super) $arg: $ty,)* }
            }
        )*)*

        impl Interaction {
            /// Called on the trusted host after decoding the public input.
            #[deny(unreachable_patterns)]
            pub fn into_event(self) -> MachineInput {
                match self {
                    $($(Self::$($wire)* => $build,)*)*
                }
            }

            /// Convert named JSON arguments to the existing transport type, before authorization.
            #[deny(unreachable_patterns)]
            pub fn from_call(method: &str, args: serde_json::Map<String, Value>) -> Result<Self> {
                Ok(match method.split_once('.') {
                    $($(Some(($service::NAME, stringify!($method))) => {
                        let $event::$method { $($arg),* } = serde_json::from_value(Value::Object(args))?;
                        Interaction::$($wire)*
                    },)*)*
                    _ => bail!("Unknown SDK method {method}"),
                })
            }

            #[allow(unused_variables)]
            pub fn access(&self) -> Access {
                match self {
                    $($(Interaction::$($wire)* => Access::$access,)*)*
                }
            }
        }
        $(
            $(impl $service<'_> {
                #[doc = $description]
                pub async fn $method(&mut self, $($arg: impl Into<$ty>),*) -> Result<reply_type!($variant)> {
                    $(let $arg: $ty = $arg.into();)*
                    decode::$variant(self.0.dispatch(Interaction::$($wire)*).await?)
                }
            })*
        )*
        #[cfg(test)]
        #[test]
        fn named_calls_match_wire_requests() -> Result<()> {
            let mut names = std::collections::HashSet::new();
            $($({
                let method_name = format!("{}.{}", $service::NAME, stringify!($method));
                $(let $arg: $ty = Default::default();)*
                let args = serde_json::from_value(json!({ $(stringify!($arg): $arg),* }))?;
                let parsed = Interaction::from_call(&method_name, args)?;
                assert!(names.insert(method_name));
                assert_eq!(parsed.access(), Access::$access);
                assert_eq!(json!(parsed), json!(Interaction::$($wire)*));
                let retention = match parsed.into_event() {
                    MachineInput::Dialog(_, event) => event.retention(),
                    MachineInput::Session(event) => event.retention(),
                };
                assert_eq!(format!("{retention:?}").to_lowercase(), stringify!($retention));
            })*)*
            assert_eq!(names.len(), describe()["operations"].as_array().unwrap().len());
            Ok(())
        }

        fn operations(group: Option<&str>) -> Vec<Value> {
            let mut items = Vec::new();
            $($(if group.is_none_or(|name| name == $service::NAME) {
                items.push(json!({
                    "event": stringify!($event),
                    "description": $description,
                    "retention": stringify!($retention),
                    "method": format!("{}.{}", $service::NAME, stringify!($method)),
                    "args": schemars::schema_for!($event::$method),
                    "access": Access::$access,
                    "reply": stringify!($variant),
                }));
            })*)*
            items
        }
    };
}

services! {
    AuthProfiles auth_profiles;
    Agents agents;
    Segments segments;
    Dialogs dialogs;
    Catalog directory;
    Rows rows;
}

include!(concat!(env!("OUT_DIR"), "/schema.rs"));
// The schema and each derive contribute their calls.
schema_interactions!(dialog_interactions session_interactions bindings);

/// Describe all operations, projections and wire schemas without opening a Machine.
pub fn describe() -> Value {
    json!({
        "operations": operations(None),
        "projections": crate::projection::schemas(),
        "request": schemars::schema_for!(Interaction),
        "reply": schemars::schema_for!(Reply),
    })
}

/// Return only the operations of one SDK group, with fully qualified method names.
pub fn describe_group(group: &str) -> Result<Value> {
    if !GROUPS.contains(&group) {
        bail!(
            "Unknown SDK group '{group}'. Available groups: {}",
            GROUPS.join(", ")
        );
    }
    Ok(group_description(group))
}

fn group_description(group: &str) -> Value {
    json!({ "operations": operations(Some(group)) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_defaults_and_overrides_keep_the_public_contract() {
        let catalog = describe();
        let operations = catalog["operations"].as_array().unwrap();
        for (event, method, reply, access) in [
            ("Cancel", "dialogs.cancel", "Submitted", "control"),
            ("Retry", "dialogs.retry", "Submitted", "control"),
            ("Send", "dialogs.send", "Queued", "control"),
            (
                "ResumeProvider",
                "auth_profiles.resume",
                "Submitted",
                "control",
            ),
            (
                "RefreshAll",
                "auth_profiles.refresh_all",
                "Directory",
                "control",
            ),
            ("Subscribe", "directory.subscribe", "Submitted", "streaming"),
            ("SendExec", "dialogs.send_exec", "Queued", "exec_approval"),
            (
                "DecideExec",
                "dialogs.decide_exec",
                "Submitted",
                "exec_approval",
            ),
        ] {
            let op = operations.iter().find(|op| op["event"] == event).unwrap();
            assert_eq!(op["method"], method);
            assert_eq!(op["reply"], reply);
            assert_eq!(op["access"], access);
        }
    }

    #[test]
    fn selection_is_not_a_machine_operation() -> Result<()> {
        let id = Uuid::nil();
        let dialogs = describe_group("dialogs")?;
        assert!(
            dialogs["operations"]
                .as_array()
                .unwrap()
                .iter()
                .all(|op| op["method"] != "dialogs.select")
        );
        let args = serde_json::from_value(json!({"dialog":id}))?;
        assert!(Interaction::from_call("dialogs.select", args).is_err());
        assert!(serde_json::from_value::<Interaction>(json!({"SelectDialog":id})).is_err());
        Ok(())
    }

    #[test]
    fn only_public_inputs_can_be_dispatched() -> Result<()> {
        for name in [
            "dialogs.answer_started",
            "dialogs.answer",
            "auth_profiles.signed_in",
        ] {
            assert!(Interaction::from_call(name, Default::default()).is_err());
        }
        for raw in [
            json!({"AnswerStarted":{}}),
            json!({"Message":[Uuid::nil(),"test"]}),
            json!("CommandAccepted"),
        ] {
            assert!(serde_json::from_value::<Interaction>(raw).is_err());
        }
        let forged = json!({"dialog":Uuid::nil(),"text":"hello","message":Uuid::nil()});
        assert!(Interaction::from_call("dialogs.send", serde_json::from_value(forged)?).is_err());
        Ok(())
    }

    // Literal fixtures keep the wire contract independent of the generating macro.
    #[test]
    fn named_calls_keep_the_existing_socket_encoding() -> Result<()> {
        let id = "00000000-0000-0000-0000-000000000001";
        for (method, args, wire) in [
            ("directory.get", json!({}), json!("List")),
            (
                "dialogs.cancel",
                json!({"dialog": id}),
                json!({"Cancel": id}),
            ),
            (
                "dialogs.send",
                json!({"dialog": id, "text":"hello"}),
                json!({"Send":[id,"hello"]}),
            ),
            (
                "auth_profiles.refresh",
                json!({"name":"work"}),
                json!({"Profile":{"Refresh":"work"}}),
            ),
            (
                "auth_profiles.refresh_all",
                json!({}),
                json!({"Profile":{"Refresh":null}}),
            ),
            (
                "agents.set_model",
                json!({"agent":"writer","model":null}),
                json!({"ConfigureAgent":["writer",{"Model":null}]}),
            ),
            (
                "directory.subscribe",
                json!({}),
                json!({"WatchDirectory":true}),
            ),
        ] {
            let named = Interaction::from_call(method, serde_json::from_value(args)?)?;
            let legacy: Interaction = serde_json::from_value(wire.clone())?;
            assert_eq!(json!(named), wire, "{method}");
            assert_eq!(legacy.access(), named.access(), "{method}");
        }
        Ok(())
    }
}

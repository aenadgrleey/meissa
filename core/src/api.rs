//! What can be asked of Machine. `schema/meissa.yaml` lists the requests, and
//! everything about them is generated from there.
use crate::{Directory, MachineClient};
use anyhow::{Result, bail};
use dialog_events::{
    DialogEvent, DialogId, Turn,
    rows::{Held, Key, Known},
};
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use uuid::Uuid;

/// What a connection has to be ready for.
#[derive(Clone, Copy, PartialEq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Control,
    Streaming,
    ExecApproval,
    Rows,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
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

include!(concat!(env!("OUT_DIR"), "/schema.rs"));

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

/// Describe all operations, projections and wire schemas without opening a Machine.
pub fn describe() -> Value {
    json!({
        "operations": all(None),
        "projections": crate::projection::schemas(),
        "request": schemars::schema_for!(Interaction),
        "reply": schemars::schema_for!(Reply),
    })
}

/// Return only the operations of one SDK group, with fully qualified method names.
pub fn describe_group(group: &str) -> Result<Value> {
    let mut groups: Vec<_> = operations().into_iter().map(|(group, _)| group).collect();
    groups.sort_unstable();
    groups.dedup();
    if !groups.contains(&group) {
        let groups = groups.join(", ");
        bail!("Unknown SDK group '{group}'. Available groups: {groups}");
    }
    Ok(group_description(group))
}

fn group_description(group: &str) -> Value {
    json!({ "operations": all(Some(group)) })
}

fn all(group: Option<&str>) -> Vec<Value> {
    let operations = operations().into_iter();
    operations
        .filter(|(own, _)| group.is_none_or(|group| group == *own))
        .map(|(_, operation)| operation)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operations_keep_the_public_contract() {
        let catalog = describe();
        let operations = catalog["operations"].as_array().unwrap();
        for (event, method, reply, access) in [
            ("Cancel", "dialogs.cancel", "Submitted", "control"),
            ("Retry", "dialogs.retry", "Submitted", "control"),
            ("Send", "dialogs.send", "Queued", "control"),
            (
                "ResumeProfile",
                "auth_profiles.resume",
                "Submitted",
                "control",
            ),
            (
                "CheckProfiles",
                "auth_profiles.refresh_all",
                "Directory",
                "control",
            ),
            (
                "WatchDirectory",
                "directory.subscribe",
                "Submitted",
                "streaming",
            ),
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

    #[test]
    fn a_named_call_is_the_request_it_describes() -> Result<()> {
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
                json!({"CheckProfile":"work"}),
            ),
            (
                "agents.set_model",
                json!({"agent":"writer","model":null}),
                json!({"SetAgentModel":["writer",null]}),
            ),
        ] {
            let named = Interaction::from_call(method, serde_json::from_value(args)?)?;
            let sent: Interaction = serde_json::from_value(wire.clone())?;
            assert_eq!(json!(named), wire, "{method}");
            assert_eq!(sent.access(), named.access(), "{method}");
        }
        Ok(())
    }
}

//! A live approval channel belongs to a single message, never to an agent or segment.
use crate::{Event, MachineStore, ProviderConfig, ProviderRegistry, terminal};
use anyhow::{Context, Result, ensure};
use dialog_segment::{Exec, Message, async_trait};
use rusqlite::params;
use serde_json::json;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

pub struct Approval {
    pub id: Uuid,
    pub cwd: PathBuf,
    pub argv: Vec<String>,
    pub decision: oneshot::Sender<bool>,
}

pub(crate) struct Control {
    cwd: PathBuf,
    prompts: mpsc::Sender<Approval>,
}

pub(crate) type Registry = Arc<Mutex<HashMap<Uuid, Control>>>;

pub struct ExecRegistration {
    registry: Registry,
    pub message: Uuid,
}

impl Drop for ExecRegistration {
    fn drop(&mut self) {
        self.registry.lock().unwrap().remove(&self.message);
    }
}

impl MachineStore {
    pub fn send_with_exec(
        &self,
        dialog: Uuid,
        text: String,
        cwd: PathBuf,
        prompts: mpsc::Sender<Approval>,
    ) -> Result<ExecRegistration> {
        ensure!(
            cwd.is_absolute() && cwd.is_dir(),
            "Expected an absolute working directory"
        );
        let cwd = cwd.canonicalize()?;
        // A queued switch determines the provider for a newly appended message.
        let provider: String = self
            .db()
            .query_row(
                "SELECT b.profile_id FROM dialogs d JOIN segment_bindings b
                 ON b.dialog=d.id AND b.segment=coalesce(
                    (SELECT segment FROM messages WHERE dialog=d.id AND kind='switch'
                     ORDER BY seq DESC LIMIT 1), d.segment)
                 WHERE d.id=?",
                [dialog.to_string()],
                |r| r.get(0),
            )
            .context("Unknown dialog")?;
        ensure!(
            !matches!(
                ProviderRegistry::open(self.clone()).by_id(&provider)?,
                ProviderConfig::Claude { .. }
            ),
            "Exec requires an OpenAI agent"
        );
        let message = Uuid::new_v4();
        let guard = ExecRegistration {
            registry: self.exec.clone(),
            message,
        };
        self.exec
            .lock()
            .unwrap()
            .insert(message, Control { cwd, prompts });
        self.append(dialog, Event::Message(message, text))?;
        Ok(guard)
    }

    pub(crate) fn take_exec(
        &self,
        dialog: Uuid,
        start: Uuid,
        messages: &[Message],
    ) -> Option<Arc<dyn Exec>> {
        let mut registry = self.exec.lock().unwrap();
        // Never extend a grant to messages from another caller in the same batch.
        let mut controls = messages.iter().filter_map(|m| registry.remove(&m.id));
        let control = controls.next()?;
        if messages.len() != 1 {
            controls.for_each(drop);
            return None;
        }
        Some(Arc::new(LocalExec {
            store: self.clone(),
            dialog,
            start,
            control,
        }))
    }
}

struct LocalExec {
    store: MachineStore,
    dialog: Uuid,
    start: Uuid,
    control: Control,
}

impl LocalExec {
    async fn approved(&self, id: Uuid, argv: &[String]) -> bool {
        let (decision, answer) = oneshot::channel();
        let request = Approval {
            id,
            cwd: self.control.cwd.clone(),
            argv: argv.to_vec(),
            decision,
        };
        if self.control.prompts.send(request).await.is_err() {
            return false;
        }
        matches!(
            tokio::time::timeout(Duration::from_secs(90), answer).await,
            Ok(Ok(true))
        )
    }
}

#[async_trait]
impl Exec for LocalExec {
    async fn run(&self, call_id: &str, argv: Vec<String>) -> Result<String> {
        let id = Uuid::new_v4();
        let cwd = &self.control.cwd;
        let valid = argv.first().is_some_and(|bin| Path::new(bin).is_absolute())
            && argv.len() <= 128
            && argv.iter().map(String::len).sum::<usize>() <= 16384
            && argv.iter().all(|a| !a.chars().any(char::is_control));
        self.store.db().execute(
            "INSERT INTO exec_calls(id,answer_start,provider_call,cwd,argv,status) VALUES(?,?,?,?,?,'requested')",
            params![id.to_string(),self.start.to_string(),call_id,cwd.to_str().context("Invalid directory")?,serde_json::to_string(&argv)?])?;
        self.store.emit_live(
            self.dialog,
            self.start,
            Event::ToolCallStarted {
                call_id: id,
                name: "exec".into(),
                description: "Local command".into(),
            },
        )?;
        let result = if !valid {
            json!({"status":"invalid","reason":"Use an absolute executable path and bounded literal arguments"})
        } else if !self.approved(id, &argv).await {
            json!({"status":"denied"})
        } else {
            // A crash here leaves an unknown outcome. Never dispatch it again.
            self.store.db().execute(
                "UPDATE exec_calls SET status='dispatched' WHERE id=?",
                [id.to_string()],
            )?;
            terminal::run(cwd, &argv).await
        };
        let output = result.to_string();
        self.store.db().execute(
            "UPDATE exec_calls SET status=?,result=? WHERE id=?",
            params![result["status"].as_str(), output, id.to_string()],
        )?;
        self.store.emit_live(
            self.dialog,
            self.start,
            Event::ToolCallFinished { call_id: id },
        )?;
        Ok(output)
    }
}

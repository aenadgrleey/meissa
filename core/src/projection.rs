//! One dedicated feed can drive multiple independent latest-value subscriptions.
use crate::{AgentSettings, Directory, MachineClient, Update, api};
use anyhow::{Result, bail};
use dialog_events::{DialogId, Segment, rows::Profile};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::sync::watch;

pub struct Observer(watch::Receiver<Directory>);

impl api::DirectoryCalls<'_> {
    /// Subscribe before reading the baseline, keeping interleaved dialog events.
    pub async fn subscribe_with_snapshot(&mut self) -> Result<Directory> {
        self.subscribe().await?;
        let initial = self.get().await?;
        // Only the snapshots preceding the List reply can be in the client queue.
        self.0.discard_old_snapshots();
        Ok(initial)
    }
}

impl MachineClient {
    /// Consumes a dedicated session. Use another client for commands and approvals.
    pub async fn observe(mut self) -> Result<Observer> {
        let initial = self.directory().subscribe_with_snapshot().await?;
        let (tx, rx) = watch::channel(initial);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tx.closed() => break,
                    update = self.next_update() => match update {
                        Ok(Update::Directory(snapshot)) => { tx.send_replace(snapshot); }
                        Ok(Update::Event(_)) => {}
                        Ok(Update::Rows(_) | Update::Views(_) | Update::Draft(_) | Update::Approval(_)) | Err(_) => break,
                    }
                }
            }
        });
        Ok(Observer(rx))
    }
}

pub struct Subscription<T> {
    source: watch::Receiver<Directory>,
    project: fn(&Directory) -> T,
    last: Option<T>,
}

impl<T: PartialEq> Subscription<T> {
    /// The first call returns the current snapshot. Later calls skip unchanged values.
    pub async fn next(&mut self) -> Result<&T> {
        loop {
            if self.last.is_some() && self.source.changed().await.is_err() {
                bail!("Machine observation ended");
            }
            let value = (self.project)(&self.source.borrow_and_update());
            if self.last.as_ref() != Some(&value) {
                return Ok(self.last.insert(value));
            }
        }
    }
}

macro_rules! projections {
    ($($service:ident $calls:ident $method:ident => $field:ident: $ty:ty;)*) => {
        #[derive(Clone, Copy, Debug, serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum Projection { $($service,)* }

        impl Projection {
            pub async fn get(self, client: &mut MachineClient) -> Result<Value> {
                match self {
                    $(Self::$service => Ok(serde_json::to_value(client.$method().get().await?)?),)*
                }
            }

            pub fn watch(self, observer: &Observer) -> Subscription<Value> {
                match self {
                    $(Self::$service => observer.subscribe(|d| json!(d.$field)),)*
                }
            }
        }
        pub(crate) fn schemas() -> Value {
            json!({ $(stringify!($method): schemars::schema_for!($ty)),* })
        }
        $(
            impl api::$calls<'_> {
                pub async fn get(&mut self) -> Result<$ty> {
                    Ok(self.0.directory().get().await?.$field)
                }
            }
            impl Observer {
                pub fn $method(&self) -> Subscription<$ty> {
                    self.subscribe(|d| d.$field.clone())
                }
            }
        )*
    };
}

impl Observer {
    fn subscribe<T>(&self, project: fn(&Directory) -> T) -> Subscription<T> {
        Subscription {
            source: self.0.clone(),
            project,
            last: None,
        }
    }
}

projections! {
    AuthProfiles AuthProfilesCalls auth_profiles => providers: Vec<Profile>;
    Agents AgentsCalls agents => agent_settings: BTreeMap<String, AgentSettings>;
    Dialogs DialogsCalls dialogs => dialogs: Vec<(DialogId, Segment)>;
    Segments SegmentsCalls segments => segment_settings: BTreeMap<DialogId, AgentSettings>;
}

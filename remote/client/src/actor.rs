//! What a screen can ask for. Only Machine changes data, so every action needs
//! a connection. When it returns, the rows it has changed are in the storage.
use crate::worker::Handle;
use anyhow::{Result, bail};
use dialog_events::DialogId;
use meissa_core::{Interaction, ProfileCommand, Registration, Reply, Setting};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone)]
pub struct Actor(pub(crate) Handle);

/// Dialogs.
impl Actor {
    pub async fn create_dialog(&self, agent: impl Into<String>) -> Result<DialogId> {
        match self.0.call(Interaction::NewDialog(agent.into())).await? {
            Reply::Selected(id) => Ok(id),
            other => bail!("Unexpected reply {other:?}"),
        }
    }

    /// Queue a message and return its ID.
    pub async fn send(&self, dialog: DialogId, text: impl Into<String>) -> Result<Uuid> {
        match self.0.call(Interaction::Send(dialog, text.into())).await? {
            Reply::Queued(id) => Ok(id),
            other => bail!("Unexpected reply {other:?}"),
        }
    }

    /// Stop the answer that is being written.
    pub async fn cancel(&self, dialog: DialogId) -> Result<()> {
        self.0.run(Interaction::Cancel(dialog)).await
    }

    pub async fn retry(&self, dialog: DialogId) -> Result<()> {
        self.0.run(Interaction::Retry(dialog)).await
    }

    /// Queue a switch. The current agent summarizes the dialog for the next one.
    pub async fn switch_agent(&self, dialog: DialogId, agent: impl Into<String>) -> Result<()> {
        let agent = agent.into();
        self.0.run(Interaction::SwitchAgent(dialog, agent)).await
    }

    pub async fn set_profile(&self, dialog: DialogId, profile: impl Into<String>) -> Result<()> {
        self.set(dialog, Setting::Profile(profile.into())).await
    }

    /// None selects the default model of the provider.
    pub async fn set_model(&self, dialog: DialogId, model: Option<String>) -> Result<()> {
        self.set(dialog, Setting::Model(model)).await
    }

    pub async fn set_instructions(&self, dialog: DialogId, text: impl Into<String>) -> Result<()> {
        self.set(dialog, Setting::Instructions(text.into())).await
    }

    async fn set(&self, dialog: DialogId, setting: Setting) -> Result<()> {
        let change = Interaction::ConfigureSegment(dialog, setting);
        self.0.run(change).await
    }
}

/// Agents. Their settings apply to segments that start later.
impl Actor {
    pub async fn add_agent(
        &self,
        name: impl Into<String>,
        profile: impl Into<String>,
        instructions: impl Into<String>,
    ) -> Result<()> {
        self.register(Registration::Agent {
            name: name.into(),
            provider: profile.into(),
            instructions: instructions.into(),
        })
        .await
    }

    pub async fn set_agent_profile(
        &self,
        agent: impl Into<String>,
        profile: impl Into<String>,
    ) -> Result<()> {
        self.set_agent(agent.into(), Setting::Profile(profile.into()))
            .await
    }

    /// None selects the default model of the provider.
    pub async fn set_agent_model(
        &self,
        agent: impl Into<String>,
        model: Option<String>,
    ) -> Result<()> {
        self.set_agent(agent.into(), Setting::Model(model)).await
    }

    pub async fn set_agent_instructions(
        &self,
        agent: impl Into<String>,
        text: impl Into<String>,
    ) -> Result<()> {
        self.set_agent(agent.into(), Setting::Instructions(text.into()))
            .await
    }

    async fn set_agent(&self, agent: String, setting: Setting) -> Result<()> {
        let change = Interaction::ConfigureAgent(agent, setting);
        self.0.run(change).await
    }

    async fn register(&self, registration: Registration) -> Result<()> {
        self.0.run(Interaction::Register(registration)).await
    }
}

/// Profiles.
impl Actor {
    /// A ChatGPT login of its own. Sign in separately.
    pub async fn add_chatgpt(&self, name: impl Into<String>) -> Result<()> {
        let name = name.into();
        self.register(Registration::Codex { name }).await
    }

    /// An existing login by its label, or the default one.
    pub async fn add_openai(&self, name: impl Into<String>, account: Option<String>) -> Result<()> {
        let name = name.into();
        self.register(Registration::OpenAi { name, account }).await
    }

    /// `key` is the suffix of an environment variable on Machine.
    pub async fn add_api_key(&self, name: impl Into<String>, key: impl Into<String>) -> Result<()> {
        self.register(Registration::OpenAiApiKey {
            name: name.into(),
            key_name: key.into(),
        })
        .await
    }

    pub async fn add_claude(
        &self,
        name: impl Into<String>,
        binary: PathBuf,
        home: PathBuf,
        anthropic_profile_name: Option<String>,
    ) -> Result<()> {
        self.register(Registration::Claude {
            name: name.into(),
            binary,
            home,
            anthropic_profile_name,
        })
        .await
    }

    pub async fn sign_in(&self, profile: impl Into<String>) -> Result<()> {
        self.profile(ProfileCommand::SignIn(profile.into())).await
    }

    pub async fn sign_out(&self, profile: impl Into<String>) -> Result<()> {
        self.profile(ProfileCommand::SignOut(profile.into())).await
    }

    /// Check one profile or all of them. The result arrives later.
    pub async fn check_profiles(&self, name: Option<String>) -> Result<()> {
        self.profile(ProfileCommand::Refresh(name)).await
    }

    pub async fn rename_profile(
        &self,
        name: impl Into<String>,
        new: impl Into<String>,
    ) -> Result<()> {
        self.profile(ProfileCommand::Rename(name.into(), new.into()))
            .await
    }

    pub async fn delete_profile(&self, name: impl Into<String>) -> Result<()> {
        self.profile(ProfileCommand::Delete(name.into())).await
    }

    /// Clear a pause. Stopped dialogs still need `retry`.
    pub async fn resume_profile(&self, name: impl Into<String>) -> Result<()> {
        self.0.run(Interaction::ResumeProvider(name.into())).await
    }

    async fn profile(&self, command: ProfileCommand) -> Result<()> {
        self.0.run(Interaction::Profile(command)).await
    }
}

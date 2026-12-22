//! Machine-local access and background checks. A credential never implements
//! Debug or Serialize and never becomes an effect or a journal entry.
mod codex;
use crate::{
    Account, AuthError, AuthProfile, AuthProfileEvent as Fact, AuthProfileState, MachineStore,
    UsageLimit, clock, store::profiles,
};
use anyhow::{Context, Result, ensure};
use dialog_segment::async_trait;
use meissa_openai_auth as openai;
use rusqlite::OptionalExtension;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Notify, task::JoinSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthAction {
    Refresh,
    SignIn,
    SignOut,
}

pub enum AuthAccess {
    ChatGpt(openai::Credentials),
    OpenAiApiKey(String),
    ClaudeCode {
        account: Option<Account>,
        plan: Option<String>,
    },
}

pub struct UsageSnapshot {
    pub plan: Option<String>,
    pub limits: Vec<UsageLimit>,
    pub allowed: Option<bool>,
}

#[async_trait]
pub trait AuthProvider: Send + Sync {
    /// Blocking. Called only on a blocking worker when opening a new connection.
    fn access(&self, profile: &AuthProfile) -> Result<Option<AuthAccess>>;
    async fn sign_in(&self, profile: &AuthProfile) -> Result<AuthAccess>;
    async fn sign_out(&self, profile: &AuthProfile) -> Result<()>;
    async fn check_status(&self, profile: &AuthProfile) -> Result<Option<AuthAccess>>;
    async fn check_limits(
        &self,
        profile: &AuthProfile,
        access: &AuthAccess,
    ) -> Result<Option<UsageSnapshot>>;
}

pub struct LocalAuth;

async fn claude(profile: &AuthProfile, action: &str) -> Result<Option<AuthAccess>> {
    let AuthProfile::Claude {
        binary,
        home,
        anthropic_profile_name,
    } = profile
    else {
        anyhow::bail!("Expected Claude Code")
    };
    let mut command = tokio::process::Command::new(binary);
    segment_claude::configure(&mut command, home, anthropic_profile_name.as_deref());
    command
        .args(["auth", action])
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    let timeout = if action == "login" { 900 } else { 30 };
    let output = tokio::time::timeout(Duration::from_secs(timeout), command.output()).await??;
    if action != "status" {
        ensure!(output.status.success(), "Claude authentication failed");
        return Ok(None);
    }
    let status: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    if status["loggedIn"] == false {
        return Ok(None);
    }
    ensure!(
        output.status.success() && status["loggedIn"] == true,
        "Unknown Claude status"
    );
    let email = status["email"].as_str().map(str::to_owned);
    let account = email.as_ref().map(|id| Account {
        id: id.clone(),
        email: email.clone(),
        display_name: None,
    });
    Ok(Some(AuthAccess::ClaudeCode {
        account,
        plan: status["subscriptionType"].as_str().map(str::to_owned),
    }))
}

#[async_trait]
impl AuthProvider for LocalAuth {
    fn access(&self, profile: &AuthProfile) -> Result<Option<AuthAccess>> {
        match profile {
            AuthProfile::OpenAi { account } => {
                Ok(openai::account(account.as_deref(), openai::Action::Read)?
                    .map(AuthAccess::ChatGpt))
            }
            AuthProfile::OpenAiApiKey { key_name } => {
                Ok(std::env::var(format!("MEISSA_OPENAI_API_KEY_{key_name}"))
                    .ok()
                    .filter(|s| !s.is_empty())
                    .map(AuthAccess::OpenAiApiKey))
            }
            _ => anyhow::bail!("Expected OpenAI profile"),
        }
    }

    async fn sign_in(&self, profile: &AuthProfile) -> Result<AuthAccess> {
        if let AuthProfile::OpenAi { account } = profile {
            let account = account.clone();
            let value = tokio::task::spawn_blocking(move || {
                openai::account(account.as_deref(), openai::Action::SignIn)
            })
            .await??;
            return Ok(AuthAccess::ChatGpt(value.context("Sign in required")?));
        }
        if matches!(profile, AuthProfile::Claude { .. }) {
            claude(profile, "login").await?;
        }
        self.check_status(profile)
            .await?
            .context("Sign in required")
    }

    async fn sign_out(&self, profile: &AuthProfile) -> Result<()> {
        match profile {
            AuthProfile::OpenAi { account } => {
                let account = account.clone();
                tokio::task::spawn_blocking(move || {
                    openai::account(account.as_deref(), openai::Action::SignOut)
                })
                .await??;
            }
            AuthProfile::Claude { .. } => {
                claude(profile, "logout").await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn check_status(&self, profile: &AuthProfile) -> Result<Option<AuthAccess>> {
        if matches!(profile, AuthProfile::Claude { .. }) {
            return claude(profile, "status").await;
        }
        let p = profile.clone();
        tokio::task::spawn_blocking(move || LocalAuth.access(&p)).await?
    }

    async fn check_limits(
        &self,
        _: &AuthProfile,
        access: &AuthAccess,
    ) -> Result<Option<UsageSnapshot>> {
        if let AuthAccess::ChatGpt(value) = access {
            let value = value.clone();
            let result = tokio::task::spawn_blocking(move || openai::usage(&value)).await??;
            return Ok(Some(codex::parse(&result)?));
        }
        // API keys and Claude auth status expose no quota snapshot.
        Ok(None)
    }
}

#[derive(Clone, Default)]
pub(crate) struct Requests {
    slots: Arc<Mutex<HashMap<String, (AuthAction, bool)>>>,
    wake: Arc<Notify>,
}

impl Requests {
    pub fn busy(&self, id: &str) -> bool {
        self.slots.lock().unwrap().contains_key(id)
    }
    pub async fn notified(&self) {
        self.wake.notified().await;
    }
    fn request(&self, id: String, action: AuthAction) -> Result<()> {
        let mut slots = self.slots.lock().unwrap();
        if let Some((current, _)) = slots.get(&id) {
            ensure!(
                action == AuthAction::Refresh || *current == action,
                "Profile operation in progress"
            );
            return Ok(());
        }
        slots.insert(id, (action, false));
        self.wake.notify_one();
        Ok(())
    }
}

impl MachineStore {
    pub fn request_auth(&self, name: Option<&str>, action: AuthAction) -> Result<()> {
        let db = self.db();
        if let Some(name) = name {
            let id = profiles::resolve(&db, name)?;
            if action == AuthAction::Refresh
                && profiles::read(&db, &id)?.is_some_and(|s| s.signed_out)
            {
                anyhow::bail!("Sign in before refreshing this profile");
            }
            self.auth.request(id, action)?;
        } else {
            ensure!(action == AuthAction::Refresh, "Select one profile");
            for state in profiles::states(&db)? {
                if !state.signed_out {
                    self.auth.request(state.profile_id, action)?;
                }
            }
        }
        Ok(())
    }
    pub fn refreshing(&self, id: &str) -> bool {
        self.auth.busy(id)
    }
}

fn decide_auth_profile(state: &AuthProfileState, now: i64) -> bool {
    let attempted = state.last_attempt_at.div_euclid(1000);
    !state.signed_out
        && (now >= attempted + 300
            || state
                .limits
                .iter()
                .filter_map(|l| l.resets_at)
                .any(|reset| reset > attempted && reset <= now))
}

pub(crate) struct AuthJobs {
    provider: Arc<dyn AuthProvider>,
    jobs: JoinSet<Result<()>>,
}

struct Reservation(Requests, String);
impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.slots.lock().unwrap().remove(&self.1);
    }
}

impl AuthJobs {
    pub fn new(provider: Arc<dyn AuthProvider>) -> Self {
        Self {
            provider,
            jobs: JoinSet::new(),
        }
    }

    pub fn dispatch(
        &mut self,
        store: &MachineStore,
        states: &[AuthProfileState],
        now: i64,
    ) -> Result<()> {
        while let Some(job) = self.jobs.try_join_next() {
            job??;
        }
        for state in states {
            let id = &state.profile_id;
            let action = {
                let pending = store.auth.slots.lock().unwrap();
                match pending.get(id) {
                    Some((_, true)) => continue,
                    Some((action, false)) => *action,
                    None if decide_auth_profile(state, now) => AuthAction::Refresh,
                    None => continue,
                }
            };
            let (revision, profile) = {
                let db = store.db();
                // A job may have finished after this scheduling page was read.
                if profiles::read(&db, id)?.as_ref() != Some(state) {
                    continue;
                }
                let Some(revision) = db
                    .query_row("SELECT revision FROM auth_profiles WHERE id=?", [id], |r| {
                        r.get::<_, i64>(0)
                    })
                    .optional()?
                else {
                    continue;
                };
                (revision, AuthProfile::load(&db, id)?)
            };
            let mut slots = store.auth.slots.lock().unwrap();
            let (actual, active) = slots.entry(id.clone()).or_insert((action, false));
            let action = *actual;
            *active = true;
            drop(slots);
            let reservation = Reservation(store.auth.clone(), id.clone());
            let store = store.clone();
            let provider = self.provider.clone();
            let profile_id = id.clone();
            let started_at = clock::now_ms()?;
            self.jobs.spawn(async move {
                let _reservation = reservation;
                let fact = check(
                    provider.as_ref(),
                    &profile,
                    profile_id.clone(),
                    action,
                    started_at,
                )
                .await
                .unwrap_or(Fact::CheckFailed {
                    profile_id,
                    started_at,
                    error: match action {
                        AuthAction::Refresh => AuthError::CheckFailed,
                        AuthAction::SignIn => AuthError::SignInFailed,
                        AuthAction::SignOut => AuthError::SignOutFailed,
                    },
                });
                let result = store.complete_auth(fact, revision);
                drop(_reservation);
                store.directory_changed();
                result
            });
        }
        Ok(())
    }

    pub async fn drain(&mut self) -> Result<()> {
        while let Some(job) = self.jobs.join_next().await {
            job??;
        }
        Ok(())
    }
}

async fn check(
    provider: &dyn AuthProvider,
    profile: &AuthProfile,
    profile_id: String,
    action: AuthAction,
    started_at: i64,
) -> Result<Fact> {
    let access = match action {
        AuthAction::SignOut => {
            provider.sign_out(profile).await?;
            return Ok(Fact::SignedOut { profile_id });
        }
        AuthAction::SignIn => provider.sign_in(profile).await?,
        AuthAction::Refresh => match provider.check_status(profile).await? {
            Some(value) => value,
            None => return Ok(Fact::SignInRequired { profile_id }),
        },
    };
    // Signing in succeeds independently of the quota service. Its
    // fact makes the profile due for an immediate noninteractive check.
    let snapshot = if action == AuthAction::Refresh {
        provider.check_limits(profile, &access).await?
    } else {
        None
    };
    let (usage_plan, limits, usage_allowed) = match snapshot {
        Some(UsageSnapshot {
            plan,
            limits,
            allowed,
        }) => {
            ensure!(
                limits.iter().all(|l| l.used_percent <= 100),
                "Invalid quota"
            );
            (plan, Some(limits), allowed)
        }
        None => (None, None, None),
    };
    let (account, plan) = match access {
        AuthAccess::ChatGpt(value) => (
            Some(Account {
                id: format!("{}:{}", value.subject, value.workspace_id),
                email: value.email,
                display_name: value.name,
            }),
            None,
        ),
        AuthAccess::OpenAiApiKey(_) => (None, None),
        AuthAccess::ClaudeCode { account, plan } => (account, plan),
    };
    if action == AuthAction::SignIn {
        return Ok(Fact::SignedIn {
            profile_id,
            account,
            plan,
        });
    }
    Ok(Fact::LimitsChecked {
        profile_id,
        account,
        plan: usage_plan.or(plan),
        limits,
        usage_allowed,
        started_at,
    })
}

#[cfg(test)]
mod tests;

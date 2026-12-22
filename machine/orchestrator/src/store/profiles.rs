//! Immutable credential locators stay local. Only their IDs appear in the journal.
use super::{MachineStore, ProjectionStore};
use crate::{
    AuthProfile, AuthProfileEvent as Fact, AuthProfileState as State, AuthStatus, Event,
    ProviderError, Record, UsageLimit,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use uuid::Uuid;

pub(crate) fn resolve(db: &Connection, name: &str) -> Result<String> {
    db.query_row(
        "SELECT profile_id FROM profile_names WHERE name=?",
        [name],
        |r| r.get(0),
    )
    .context("Unknown auth profile")
}

pub(crate) fn states(db: &Connection) -> Result<Vec<State>> {
    let mut q =
        db.prepare_cached("SELECT state FROM auth_profiles ORDER BY json_extract(state,'$.name')")?;
    let mut rows = q.query([])?;
    let mut all = Vec::new();
    while let Some(row) = rows.next()? {
        all.push(serde_json::from_str(row.get_ref(0)?.as_str()?)?);
    }
    Ok(all)
}

pub(crate) fn read(db: &Connection, id: &str) -> Result<Option<State>> {
    let json: Option<String> = db
        .query_row("SELECT state FROM auth_profiles WHERE id=?", [id], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(json.map(|s| serde_json::from_str(&s)).transpose()?)
}

impl ProjectionStore {
    pub fn auth_profiles(&self) -> Result<Vec<State>> {
        states(&self.journal.db())
    }

    pub fn auth_profile(&self, id: &str) -> Result<Option<State>> {
        read(&self.journal.db(), id)
    }
}

impl MachineStore {
    pub(super) fn import_profiles(&self) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        if tx.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? != 0 {
            return Ok(());
        }
        let rows = tx
            .prepare("SELECT id,config FROM providers ORDER BY rowid")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut last = None;
        for (name, config) in rows {
            let profile = AuthProfile::decode(&config)?;
            let fact = register(&tx, &name, &profile, true)?;
            if fact.profile_id() != name {
                tx.execute(
                    "UPDATE agents SET provider=? WHERE provider=?",
                    params![fact.profile_id(), name],
                )?;
            }
            last = Some(
                self.insert(&tx, Uuid::nil(), Event::AuthProfile(fact).into())?
                    .0,
            );
        }
        if !states(&tx)?.is_empty() {
            tx.execute("INSERT OR IGNORE INTO segment_bindings(dialog,segment,agent,profile_id,instructions,model)
                SELECT e.dialog,coalesce(json_extract(e.payload,'$.Created.id'),json_extract(e.payload,'$.Switch.id')),
                a.id,a.provider,a.instructions,a.model FROM events e JOIN agents a
                ON a.id=coalesce(json_extract(e.payload,'$.Created.agent'),json_extract(e.payload,'$.Switch.agent'))",[])?;
        }
        tx.pragma_update(None, "user_version", 1)?;
        if let Some(seq) = last {
            self.publish(tx, seq)
        } else {
            Ok(tx.commit()?)
        }
    }

    pub(crate) fn add_profile(&self, name: &str, config: AuthProfile) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let fact = register(&tx, name, &config, false)?;
        let (seq, _) = self.insert(&tx, Uuid::nil(), Event::AuthProfile(fact).into())?;
        self.publish(tx, seq)
    }

    pub(crate) fn complete_auth(&self, fact: Fact, revision: i64) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        // An explicit logout is authoritative even when a late request failed.
        let explicit = matches!(fact, Fact::SignedOut { .. } | Fact::SignedIn { .. });
        // A newer provider rejection supersedes a check already in progress.
        if !explicit
            && !tx
                .prepare_cached("SELECT 1 FROM auth_profiles WHERE id=? AND revision=?")?
                .exists(params![fact.profile_id(), revision])?
        {
            return Ok(());
        }
        let (seq, _) = self.insert(&tx, Uuid::nil(), Event::AuthProfile(fact).into())?;
        self.publish(tx, seq)
    }
}

fn register(tx: &Transaction<'_>, name: &str, config: &AuthProfile, legacy: bool) -> Result<Fact> {
    for state in states(tx)? {
        if AuthProfile::load(tx, &state.profile_id)? == *config {
            return Ok(Fact::AliasAdded {
                profile_id: state.profile_id,
                name: name.into(),
            });
        }
    }
    let mut profile_id = name.to_string();
    if !legacy {
        // Never reattach an old agent to a newly registered profile of the same name.
        if tx
            .prepare_cached("SELECT 1 FROM providers WHERE id=?")?
            .exists([name])?
        {
            profile_id = Uuid::new_v4().to_string();
        }
        tx.execute(
            "INSERT INTO providers VALUES(?,?)",
            params![profile_id, serde_json::to_string(config)?],
        )?;
    }
    Ok(Fact::Created {
        profile_id,
        name: name.into(),
    })
}

pub(crate) fn stopped(s: &State) -> bool {
    s.status == AuthStatus::SignInRequired
        || s.usage_allowed == Some(false)
        || s.limits.iter().any(|l| {
            l.used_percent >= 100
                && (l.source == crate::LimitSource::Rejection
                    || (l.source == crate::LimitSource::Provider && s.usage_allowed.is_none()))
        })
}

fn rejected(s: &mut State, error: &ProviderError) {
    match error {
        ProviderError::AuthenticationRequired => s.status = AuthStatus::SignInRequired,
        ProviderError::UsageLimitReached { resets_at } => {
            s.limits
                .retain(|l| l.source != crate::LimitSource::Rejection);
            s.limits.push(UsageLimit {
                source: crate::LimitSource::Rejection,
                id: "rejection".into(),
                name: "Request limit".into(),
                used_percent: 100,
                resets_at: *resets_at,
            });
        }
        _ => {}
    }
}

pub(super) fn apply(tx: &Transaction<'_>, record: &Record) -> Result<()> {
    let event = &record.envelope.event;
    let at = record.envelope.created_at;
    let id = match event {
        Event::AuthProfile(f) => f.profile_id(),
        Event::ProviderFailed {
            provider,
            error: ProviderError::UsageLimitReached { .. } | ProviderError::AuthenticationRequired,
            ..
        }
        | Event::ResumeProvider(provider) => provider,
        _ => return Ok(()),
    };
    let mut s = match read(tx, id)? {
        Some(s) => s,
        None if matches!(event, Event::AuthProfile(Fact::Created { .. })) => State {
            profile_id: id.into(),
            last_attempt_at: at,
            ..Default::default()
        },
        None if matches!(event, Event::AuthProfile(_)) => anyhow::bail!("Unknown auth profile"),
        None => return Ok(()), // Pre-migration journal or a late result after deletion.
    };
    let mut invalidate = true;
    match event {
        Event::ProviderFailed { error, .. } => rejected(&mut s, error),
        Event::ResumeProvider(_) => s
            .limits
            .retain(|l| l.source != crate::LimitSource::Rejection),
        Event::AuthProfile(fact) => match fact {
            Fact::Created { name, .. }
            | Fact::AliasAdded { name, .. }
            | Fact::Renamed { name, .. } => {
                if matches!(fact, Fact::Renamed { .. }) {
                    tx.execute("DELETE FROM profile_names WHERE name=?", [&s.name])?;
                }
                tx.execute("INSERT INTO profile_names VALUES(?,?)", params![name, id])?;
                if !matches!(fact, Fact::AliasAdded { .. }) {
                    s.name = name.clone();
                }
                invalidate = matches!(fact, Fact::Created { .. });
                // An upgraded database may already have a pause under a legacy alias.
                if let Some(json) = tx
                    .query_row(
                        "SELECT error FROM provider_pauses WHERE provider=?",
                        [name],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                {
                    rejected(&mut s, &serde_json::from_str(&json)?);
                }
            }
            Fact::CodexHomeSet { .. } => {
                s.limits
                    .retain(|l| l.source != crate::LimitSource::Informational);
                s.limits_available = false;
                s.usage_allowed = None;
                s.plan = None;
            }
            Fact::Deleted { .. } => {
                tx.execute("DELETE FROM profile_names WHERE profile_id=?", [id])?;
                tx.execute("DELETE FROM auth_profiles WHERE id=?", [id])?;
                tx.execute("DELETE FROM provider_pauses WHERE provider=?", [id])?;
                return Ok(());
            }
            Fact::SignedOut { .. } | Fact::SignInRequired { .. } => {
                s.status = AuthStatus::SignInRequired;
                s.last_attempt_at = at;
                s.last_error = None;
                s.signed_out = matches!(fact, Fact::SignedOut { .. });
                s.generation = record.seq;
                if s.signed_out {
                    s.account = None;
                    s.plan = None;
                    s.limits.clear();
                    s.last_checked_at = None;
                    s.limits_available = false;
                    s.usage_allowed = None;
                }
            }
            Fact::SignedIn { account, plan, .. } | Fact::LimitsChecked { account, plan, .. } => {
                let changed = s.account.is_some()
                    && s.account.as_ref().map(|a| &a.id) != account.as_ref().map(|a| &a.id);
                if changed || matches!(fact, Fact::SignedIn { .. }) {
                    s.generation = record.seq;
                }
                if changed {
                    s.last_checked_at = None;
                    s.limits_available = false;
                    s.usage_allowed = None;
                    s.limits.clear();
                }
                s.status = AuthStatus::Authorized;
                s.signed_out = false;
                s.account = account.clone();
                s.plan = plan.clone();
                s.last_error = None;
                if let Fact::LimitsChecked {
                    started_at,
                    limits,
                    usage_allowed,
                    ..
                } = fact
                {
                    s.last_attempt_at = *started_at;
                    s.last_checked_at = Some(at);
                    s.limits_available = limits.is_some();
                    s.usage_allowed = *usage_allowed;
                    let now = started_at.div_euclid(1000);
                    s.limits.retain(|l| {
                        let still_current = l.resets_at.is_none_or(|t| t > now);
                        still_current && limits.is_none()
                    });
                    if let Some(limits) = limits {
                        ensure!(
                            limits.iter().all(|l| l.used_percent <= 100),
                            "Invalid usage percentage"
                        );
                        s.limits.extend(limits.iter().cloned());
                    }
                } else {
                    s.last_attempt_at = 0;
                }
                let pause: Option<String> = tx
                    .query_row(
                        "SELECT error FROM provider_pauses WHERE provider=?",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(json) = pause
                    && matches!(
                        serde_json::from_str(&json)?,
                        ProviderError::AuthenticationRequired
                            | ProviderError::UsageLimitReached { .. }
                    )
                    && !stopped(&s)
                {
                    tx.execute("DELETE FROM provider_pauses WHERE provider=?", [id])?;
                    tx.execute("DELETE FROM pause_sources WHERE provider=?", [id])?;
                }
            }
            Fact::CheckFailed {
                error, started_at, ..
            } => {
                s.last_error = Some(*error);
                s.last_attempt_at = *started_at;
            }
        },
        _ => unreachable!(),
    }
    tx.execute(
        "INSERT INTO auth_profiles VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET
         state=excluded.state,revision=CASE WHEN ? THEN excluded.revision ELSE revision END",
        params![id, serde_json::to_string(&s)?, record.seq, invalidate],
    )?;
    Ok(())
}

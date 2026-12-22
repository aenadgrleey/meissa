use super::*;
use crate::{AgentRegistry, Event, LimitSource, MachineOrchestrator, ProviderRegistry, Segment};
use dialog_events::Setting;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Default)]
struct Fake {
    checks: AtomicUsize,
    fail: AtomicBool,
    exhausted: AtomicBool,
}

fn limit(percent: u8, reset: i64) -> UsageLimit {
    UsageLimit {
        id: "primary".into(),
        name: "Window".into(),
        used_percent: percent,
        resets_at: Some(reset),
        source: LimitSource::Provider,
    }
}

#[async_trait]
impl AuthProvider for Fake {
    fn access(&self, _: &AuthProfile) -> Result<Option<AuthAccess>> {
        panic!("no inference expected")
    }
    async fn sign_in(&self, _: &AuthProfile) -> Result<AuthAccess> {
        panic!("unexpected interactive login")
    }
    async fn sign_out(&self, _: &AuthProfile) -> Result<()> {
        Ok(())
    }
    async fn check_status(&self, _: &AuthProfile) -> Result<Option<AuthAccess>> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        tokio::task::yield_now().await;
        Ok(Some(AuthAccess::OpenAiApiKey("never-persist-this".into())))
    }
    async fn check_limits(&self, _: &AuthProfile, _: &AuthAccess) -> Result<Option<UsageSnapshot>> {
        ensure!(
            !self.fail.load(Ordering::SeqCst),
            "private service diagnostic"
        );
        let used = if self.exhausted.load(Ordering::SeqCst) {
            100
        } else {
            12
        };
        Ok(Some(UsageSnapshot {
            plan: Some("test".into()),
            limits: vec![limit(used, crate::policy::now() + 90)],
            allowed: Some(used < 100),
        }))
    }
}

async fn drain(store: &MachineStore, auth: Arc<Fake>) -> Result<()> {
    let stop = CancellationToken::new();
    stop.cancel();
    MachineOrchestrator::with_auth(store.clone(), auth)
        .run(stop)
        .await
}

#[test]
fn checks_each_reset_once_and_polls_after_five_minutes() {
    let mut s = AuthProfileState {
        last_attempt_at: 100_123,
        limits: vec![limit(42, 156), limit(19, 177)],
        ..Default::default()
    };
    assert!(!decide_auth_profile(&s, 155));
    assert!(decide_auth_profile(&s, 156));
    s.last_attempt_at = 156_055;
    assert!(!decide_auth_profile(&s, 156));
    assert!(decide_auth_profile(&s, 177));
    s.last_attempt_at = 177_000;
    assert!(!decide_auth_profile(&s, 476));
    assert!(decide_auth_profile(&s, 477));
    s.signed_out = true;
    assert!(!decide_auth_profile(&s, 999));
}

#[tokio::test]
async fn manual_checks_without_dialogs_coalesce_and_rebuild_without_secrets() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let store = MachineStore::open(&path)?;
    let profiles = ProviderRegistry::open(store.clone());
    profiles.add("personal", AuthProfile::OpenAi { account: None })?;
    profiles.add("alias", AuthProfile::OpenAi { account: None })?;
    profiles.add(
        "work",
        AuthProfile::OpenAi {
            account: Some("work".into()),
        },
    )?;
    let fake = Arc::new(Fake::default());
    store.request_auth(None, AuthAction::Refresh)?;
    store.request_auth(Some("alias"), AuthAction::Refresh)?;
    drain(&store, fake.clone()).await?;
    assert_eq!(fake.checks.load(Ordering::SeqCst), 2);
    let first = store.projections().auth_profile("personal")?.unwrap();
    assert_eq!(first.limits[0].used_percent, 12);
    assert!(first.last_checked_at.is_some());
    assert!(!store.refreshing("personal"));
    fake.fail.store(true, Ordering::SeqCst);
    store.request_auth(Some("personal"), AuthAction::Refresh)?;
    drain(&store, fake.clone()).await?;
    let later = store.projections().auth_profile("personal")?.unwrap();
    assert_eq!(later.last_error, Some(AuthError::CheckFailed));
    assert_eq!(later.last_checked_at, first.last_checked_at);
    assert_eq!(later.limits, first.limits);
    let records = store.journal().since(0)?;
    for record in records {
        assert!(
            record
                .envelope
                .for_publication(crate::Recipient::Remote(Uuid::new_v4()))
                .is_none()
        );
        let json = serde_json::to_string(&record.envelope.event)?;
        assert!(
            !json.contains("never-persist-this") && !json.contains("private service diagnostic")
        );
    }
    store.db().execute_batch("DROP TABLE auth_profiles")?;
    drop((profiles, store));
    let store = MachineStore::open(&path)?;
    assert_eq!(store.projections().auth_profile("personal")?, Some(later));
    Ok(())
}

#[tokio::test]
async fn due_reset_checks_an_idle_profile_once_and_does_not_retry_a_stopped_dialog() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = MachineStore::open(&dir.path().join("db"))?;
    let server = provider_tests::openai::Server::start().await;
    ProviderRegistry::open(store.clone()).add("work", AuthProfile::Fixture(server.port))?;
    AgentRegistry::open(store.clone()).add("a", "work", "")?;
    let fake = Arc::new(Fake::default());
    fake.exhausted.store(true, Ordering::SeqCst);
    store.request_auth(None, AuthAction::Refresh)?;
    drain(&store, fake.clone()).await?;
    let dialog = Uuid::new_v4();
    store.append(
        dialog,
        Event::Created(Segment {
            id: Uuid::new_v4(),
            agent: "a".into(),
        }),
    )?;
    store.append(dialog, Event::Message(Uuid::new_v4(), "held".into()))?;
    drain(&store, fake.clone()).await?;
    assert!(store.projections().dialog(dialog)?.blocked);
    fake.exhausted.store(false, Ordering::SeqCst);
    let now = crate::policy::now();
    store.commit(
        Uuid::nil(),
        Event::AuthProfile(Fact::LimitsChecked {
            profile_id: "work".into(),
            account: None,
            plan: None,
            limits: Some(vec![limit(100, now)]),
            usage_allowed: Some(false),
            started_at: (now - 1) * 1000,
        })
        .into(),
    )?;
    drain(&store, fake.clone()).await?;
    assert_eq!(fake.checks.load(Ordering::SeqCst), 2);
    assert_eq!(
        store.projections().auth_profile("work")?.unwrap().limits[0].used_percent,
        12
    );
    drain(&store, fake.clone()).await?;
    assert!(server.requests().is_empty());
    store.append(dialog, Event::Retry)?;
    drain(&store, fake).await?;
    assert_eq!(server.requests().len(), 1);
    Ok(())
}

#[test]
fn names_are_mutable_and_recreating_a_profile_cannot_redirect_a_segment() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = MachineStore::open(&dir.path().join("db"))?;
    let profiles = ProviderRegistry::open(store.clone());
    let agents = AgentRegistry::open(store.clone());
    profiles.add("one", AuthProfile::OpenAi { account: None })?;
    agents.add("a", "one", "original")?;
    let dialog = Uuid::new_v4();
    let segment = Uuid::new_v4();
    store.append(
        dialog,
        Event::Created(Segment {
            id: segment,
            agent: "a".into(),
        }),
    )?;
    profiles.rename("one", "two")?;
    assert_eq!(profiles.id("two")?, "one");
    profiles.delete("two")?;
    profiles.add(
        "one",
        AuthProfile::OpenAi {
            account: Some("work".into()),
        },
    )?;
    assert_ne!(profiles.id("one")?, agents.get("a")?.auth_profile_id);
    assert_eq!(agents.segment(dialog, segment)?.auth_profile_id, "one");
    agents.configure("a", Setting::Profile("one".into()))?;
    let repaired = agents.segment(dialog, segment)?.auth_profile_id;
    assert_eq!(repaired, profiles.id("one")?);
    profiles.add("other", AuthProfile::OpenAi { account: None })?;
    agents.configure("a", Setting::Profile("other".into()))?;
    assert_eq!(agents.segment(dialog, segment)?.auth_profile_id, repaired);
    Ok(())
}

#[tokio::test]
async fn reset_during_a_reply_does_not_release_the_following_message() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = MachineStore::open(&dir.path().join("db"))?;
    let server = provider_tests::openai::Server::start().await;
    ProviderRegistry::open(store.clone()).add("work", AuthProfile::Fixture(server.port))?;
    AgentRegistry::open(store.clone()).add("a", "work", "")?;
    let dialog = Uuid::new_v4();
    let segment = Uuid::new_v4();
    let first = Uuid::new_v4();
    store.append(
        dialog,
        Event::Created(Segment {
            id: segment,
            agent: "a".into(),
        }),
    )?;
    store.append(dialog, Event::Message(first, "sent".into()))?;
    let (_, start) = store.commit(
        dialog,
        Event::AnswerStarted {
            segment,
            messages: vec![first],
        }
        .into(),
    )?;
    store.append(dialog, Event::Message(Uuid::new_v4(), "later".into()))?;
    for used in [100, 1] {
        store.commit(
            Uuid::nil(),
            Event::AuthProfile(Fact::LimitsChecked {
                profile_id: "work".into(),
                account: None,
                plan: None,
                limits: Some(vec![limit(used, crate::policy::now() + 60)]),
                usage_allowed: Some(used < 100),
                started_at: clock::now_ms()?,
            })
            .into(),
        )?;
    }
    assert!(store.projections().dialog(dialog)?.flight.is_some());
    store.commit(
        dialog,
        crate::store::Entry::from(Event::Answer {
            text: "received".into(),
        })
        .caused_by(start),
    )?;
    drain(&store, Arc::new(Fake::default())).await?;
    let state = store.projections().dialog(dialog)?;
    assert!(state.last_answer_id.is_some() && state.blocked);
    assert_eq!(state.pending().count(), 1);
    assert!(server.requests().is_empty());
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn a_late_refresh_cannot_undo_a_newer_provider_rejection() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = MachineStore::open(&dir.path().join("db"))?;
    ProviderRegistry::open(store.clone()).add("work", AuthProfile::OpenAi { account: None })?;
    AgentRegistry::open(store.clone()).add("writer", "work", "")?;
    let dialog = Uuid::new_v4();
    store.append(
        dialog,
        Event::Created(Segment {
            id: Uuid::new_v4(),
            agent: "writer".into(),
        }),
    )?;
    let fake = Arc::new(Fake::default());
    let mut jobs = AuthJobs::new(fake.clone());
    let now = crate::policy::now();
    store.request_auth(Some("work"), AuthAction::Refresh)?;
    jobs.dispatch(&store, &store.projections().auth_profiles()?, now)?;
    assert!(store.refreshing("work"));
    // Do not yield to the spawned check until the rejection has committed.
    store.commit(
        dialog,
        Event::ProviderFailed {
            provider: "work".into(),
            error: crate::ProviderError::UsageLimitReached {
                resets_at: Some(now + 60),
            },
            retry_at: None,
        }
        .into(),
    )?;
    let changes = store.subscribe();
    jobs.drain().await?;
    assert_eq!(fake.checks.load(Ordering::SeqCst), 1);
    assert!(!changes.has_changed()?);
    let state = store.projections().auth_profile("work")?.unwrap();
    assert!(profiles::stopped(&state));
    assert_eq!(state.limits[0].source, LimitSource::Rejection);

    // A new check scheduled after that refusal can report recovery.
    store.request_auth(Some("work"), AuthAction::Refresh)?;
    jobs.dispatch(&store, &[state], now)?;
    jobs.drain().await?;
    let state = store.projections().auth_profile("work")?.unwrap();
    assert_eq!(state.usage_allowed, Some(true));
    assert!(!profiles::stopped(&state));
    Ok(())
}

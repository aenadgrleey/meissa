//! Exercise the same public API as the terminal client without importing the CLI.
use anyhow::Result;
use dialog_orchestrator::{
    AgentRegistry, Event, MachineOrchestrator, MachineStore, ProviderConfig, ProviderRegistry,
    Segment,
};
use provider_tests::ClaudeServer;
use tokio::time::{Duration, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

async fn drain(store: MachineStore) -> Result<()> {
    let stop = CancellationToken::new();
    stop.cancel();
    timeout(
        Duration::from_secs(30),
        MachineOrchestrator::new(store).run(stop),
    )
    .await?
}

#[tokio::test]
async fn restart_preserves_a_segment_and_switch_passes_only_the_summary() -> Result<()> {
    let server = ClaudeServer::start().await?;
    let path = server.path().join("dialogs.db");
    let store = MachineStore::open(&path)?;
    ProviderRegistry::open(store.clone()).add(
        "local",
        ProviderConfig::Claude {
            binary: server.launcher().into(),
            anthropic_profile_name: None,
            home: server.path().join("profile"),
        },
    )?;
    let agents = AgentRegistry::open(store.clone());
    agents.add("writer", "local", "")?;
    agents.add("reviewer", "local", "Be brief")?;
    drop(agents);
    let id = Uuid::new_v4();
    let writer = Uuid::new_v4();
    store.append(
        id,
        Event::Created(Segment {
            id: writer,
            agent: "writer".into(),
        }),
    )?;
    store.append(id, Event::Message(Uuid::new_v4(), "first".into()))?;
    drain(store).await?;

    let store = MachineStore::open(&path)?;
    let reviewer = Uuid::new_v4();
    store.append(id, Event::Message(Uuid::new_v4(), "second".into()))?;
    store.append(
        id,
        Event::Switch(Segment {
            id: reviewer,
            agent: "reviewer".into(),
        }),
    )?;
    store.append(id, Event::Message(Uuid::new_v4(), "review".into()))?;
    drain(store.clone()).await?;
    let mut segments = Vec::new();
    let mut answers = Vec::new();
    let mut boundary = None;
    for record in store.journal().since(0)? {
        match record.envelope.event {
            Event::AnswerStarted { segment, .. } => segments.push(segment),
            Event::Answer { text } => answers.push((record.envelope.id, text)),
            Event::SummaryStarted {
                segment,
                covers_up_to,
            } => {
                assert_eq!(segment, writer);
                assert_eq!(answers.len(), 2);
                assert_eq!(covers_up_to, answers[1].0);
                boundary = Some(covers_up_to);
            }
            Event::SummaryFinished { covers_up_to } => {
                assert_eq!(boundary, Some(covers_up_to));
                let wire = serde_json::to_value(
                    record
                        .envelope
                        .for_publication(dialog_orchestrator::Recipient::Remote(Uuid::new_v4()))
                        .unwrap(),
                )?;
                assert_eq!(
                    wire["event"],
                    serde_json::json!({"SummaryFinished":{"covers_up_to":covers_up_to}})
                );
            }
            _ => {}
        }
    }
    assert!(boundary.is_some());
    assert_eq!(segments, [writer, writer, reviewer]);
    assert_eq!(answers.len(), 3);
    assert_eq!(answers[1].1, "again");
    let prompts = server.prompts();
    assert_eq!(prompts.len(), 4);
    assert!(prompts[3].contains("Be brief") && prompts[3].contains("привет"));
    assert!(!prompts[3].contains("second"));
    drain(store).await?;
    assert_eq!(prompts, server.prompts());
    Ok(())
}

#[tokio::test]
async fn one_store_publishes_committed_changes_to_both_readers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = MachineStore::open(&dir.path().join("machine.db"))?;
    let writer = store.clone();
    let journal = store.journal().clone();
    let projections = store.projections().clone();
    let mut changes = store.subscribe();
    ProviderRegistry::open(writer.clone())
        .add("local", ProviderConfig::OpenAi { account: None })?;
    AgentRegistry::open(writer.clone()).add("agent", "local", "")?;
    let id = Uuid::new_v4();
    assert!(!projections.has_dialog(id)?);
    let seq = writer.append(
        id,
        Event::Created(Segment {
            id: Uuid::new_v4(),
            agent: "agent".into(),
        }),
    )?;
    timeout(Duration::from_secs(1), changes.changed()).await??;
    assert_eq!(*changes.borrow(), seq);
    assert!(projections.has_dialog(id)?);
    let records = journal.dialog_page(id, 0, seq, 1)?;
    assert_eq!(records[0].seq, seq);
    assert!(matches!(records[0].envelope.event, Event::Created(_)));
    Ok(())
}

#[test]
fn invalid_client_commands_never_enter_the_log() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = MachineStore::open(&dir.path().join("dialogs.db"))?;
    let id = Uuid::new_v4();
    let segment = Segment {
        id: Uuid::new_v4(),
        agent: "agent".into(),
    };
    assert!(
        store
            .append(id, Event::Message(Uuid::new_v4(), "orphan".into()))
            .is_err()
    );
    assert!(store.append(id, Event::Created(segment.clone())).is_err());
    assert!(store.journal().since(0)?.is_empty());
    ProviderRegistry::open(store.clone()).add("local", ProviderConfig::OpenAi { account: None })?;
    AgentRegistry::open(store.clone()).add("agent", "local", "")?;
    let seq = store.append(id, Event::Created(segment.clone()))?;
    let changes = store.subscribe();
    for event in [
        Event::Created(segment),
        Event::Message(Uuid::new_v4(), " ".into()),
        Event::Answer {
            text: "forged".into(),
        },
        Event::Switched,
        Event::ResumeProvider("local".into()),
    ] {
        assert!(store.append(id, event).is_err());
    }
    assert!(!changes.has_changed()?);
    assert!(store.journal().since(seq)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn idle_cancel_gets_one_rejection_even_after_replay() -> Result<()> {
    use dialog_orchestrator::{Kind, RejectionReason, Scope};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let store = MachineStore::open(&path)?;
    ProviderRegistry::open(store.clone()).add("local", ProviderConfig::OpenAi { account: None })?;
    AgentRegistry::open(store.clone()).add("writer", "local", "")?;
    let dialog = Uuid::new_v4();
    let after = store.append(
        dialog,
        Event::Created(Segment {
            id: Uuid::new_v4(),
            agent: "writer".into(),
        }),
    )?;
    store.append(dialog, Event::Cancel)?;
    drain(store.clone()).await?;
    let records = store.journal().since(after)?;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].envelope.event.kind(), Kind::Command);
    assert_eq!(records[1].envelope.event.kind(), Kind::Feedback);
    assert_eq!(
        records[1].envelope.event.scope(),
        &[Scope::OwnerMachine, Scope::Remotes]
    );
    assert!(
        records
            .iter()
            .all(|r| r.envelope.created_at > 0 && !r.envelope.id.is_nil())
    );
    assert_ne!(records[0].envelope.id, records[1].envelope.id);
    assert_eq!(records[1].envelope.caused_by, Some(records[0].envelope.id));
    assert!(matches!(
        records[1].envelope.event,
        Event::CommandRejected {
            reason: RejectionReason::NoActiveGeneration
        }
    ));
    drop(store);
    let store = MachineStore::open(&path)?;
    drain(store.clone()).await?;
    assert!(store.journal().since(records[1].seq)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn peer_notification_keeps_its_addresses_across_restart() -> Result<()> {
    use dialog_orchestrator::{Recipient, Retention, Scope};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let store = MachineStore::open(&path)?;
    let owner = store.machine_id();
    ProviderRegistry::open(store.clone()).add("local", ProviderConfig::OpenAi { account: None })?;
    let agents = AgentRegistry::open(store.clone());
    agents.add("writer", "local", "private instructions")?;
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    assert!(agents.announce_change("writer", &[]).is_err());
    assert!(agents.announce_change("writer", &[owner]).is_err());
    assert!(agents.announce_change("writer", &[Uuid::nil()]).is_err());
    assert!(agents.announce_change("unknown", &[a]).is_err());
    let event_id = agents.announce_change("writer", &[a, b])?;
    drop(agents);
    drop(store);
    let store = MachineStore::open(&path)?;
    assert_eq!(store.machine_id(), owner);
    drain(store.clone()).await?;
    let mut log = store.journal().since(0)?;
    assert_eq!(log.len(), 2);
    assert!(
        log[0]
            .envelope
            .for_publication(Recipient::Machine(a))
            .is_none()
    );
    let e = log.pop().unwrap().envelope;
    assert_eq!(e.id, event_id);
    assert_eq!(e.event.scope(), [Scope::OwnerMachine, Scope::OtherMachines]);
    assert_eq!(e.event.retention(), Retention::Durable);
    assert!(e.for_publication(Recipient::Remote(a)).is_none());
    assert!(
        e.for_publication(Recipient::Machine(Uuid::new_v4()))
            .is_none()
    );
    assert!(e.for_publication(Recipient::Machine(b)).is_some());
    let wire = serde_json::to_value(e.for_publication(Recipient::Machine(a)).unwrap())?;
    assert_eq!(
        wire["event"],
        serde_json::json!({"AgentConfigurationChanged":{"agent":"writer"}})
    );
    assert!(!wire.to_string().contains(&b.to_string()));
    assert!(!wire.to_string().contains("private"));
    assert!(wire.get("seq").is_none());
    Ok(())
}

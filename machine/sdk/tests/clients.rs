use anyhow::{Result, bail};
use meissa_sdk::{
    Directory, Event, Machine, MeissaClient, ProfileCommand, Registration, Reply, Request, Setting,
    Update,
};
use tokio::{
    net::UnixListener,
    time::{Duration, timeout},
};

async fn list(client: &mut MeissaClient) -> Result<Directory> {
    let Reply::Directory(directory) = client.request(Request::List).await? else {
        bail!("expected a directory")
    };
    Ok(directory)
}

#[tokio::test]
async fn embedded_and_socket_clients_control_the_same_machine() -> Result<()> {
    timeout(Duration::from_secs(10), async {
        let root = tempfile::tempdir()?;
        let db = root.path().join("machine.db");
        let path = root.path().join("peer.sock");
        let mut machine = Machine::open(&db)?;
        let mut local = machine.client().await?;
        assert!(!path.exists());
        for name in ["work", "personal"] {
            local
                .request(Request::Register(Registration::Codex { name: name.into() }))
                .await?;
        }
        local
            .request(Request::Register(Registration::Agent {
                name: "writer".into(),
                provider: "work".into(),
                instructions: "original".into(),
            }))
            .await?;
        let listener = UnixListener::bind(&path)?;
        let (remote, accepted) = tokio::join!(MeissaClient::connect(&path), async {
            let (peer, _) = listener.accept().await?;
            machine.accept(peer)
        });
        accepted?;
        let mut remote = remote?;
        assert!(remote.has_agents);
        let Reply::Selected(id) = remote
            .request(Request::CreateDialog("writer".into()))
            .await?
        else {
            bail!("expected a new dialog")
        };
        let created = local.next_event().await?;
        assert_eq!(created.dialog, id);
        assert!(matches!(created.event, Event::Created(_)));
        local.request(Request::WatchDirectory(true)).await?;
        remote
            .request(Request::ConfigureSegment(
                id,
                Setting::Profile("personal".into()),
            ))
            .await?;
        loop {
            match local.next_update().await? {
                Update::Directory(d)
                    if d.segment_settings[&id].profile.as_deref() == Some("personal") =>
                {
                    break;
                }
                Update::Directory(_) => continue,
                _ => bail!("unexpected update"),
            }
        }
        local
            .request(Request::ConfigureAgent(
                "writer".into(),
                Setting::Instructions("new".into()),
            ))
            .await?;
        assert!(
            remote
                .request(Request::ConfigureSegment(
                    id,
                    Setting::Model(Some("--flag".into()))
                ))
                .await
                .is_err()
        );
        assert!(
            remote
                .request(Request::ConfigureSegment(
                    id,
                    Setting::Profile("missing".into())
                ))
                .await
                .is_err()
        );
        let dir = list(&mut remote).await?;
        assert_eq!(dir.agent_settings["writer"].instructions, "new");
        assert_eq!(
            dir.agent_settings["writer"].profile.as_deref(),
            Some("work")
        );
        assert_eq!(dir.segment_settings[&id].instructions, "original");
        assert_eq!(
            dir.segment_settings[&id].profile.as_deref(),
            Some("personal")
        );
        assert!(dir.segment_settings[&id].model.is_none());
        local
            .request(Request::Profile(ProfileCommand::Rename(
                "work".into(),
                "team".into(),
            )))
            .await?;
        assert_eq!(
            list(&mut remote).await?.agent_settings["writer"]
                .profile
                .as_deref(),
            Some("team")
        );
        machine.shutdown().await?;
        assert!(local.request(Request::List).await.is_err());
        assert!(remote.request(Request::List).await.is_err());
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn one_observer_tracks_four_views_while_commands_continue() -> Result<()> {
    timeout(Duration::from_secs(10), async {
        let root = tempfile::tempdir()?;
        let mut machine = Machine::open(&root.path().join("views.db"))?;
        let mut sdk = machine.client().await?;
        let views = machine.client().await?.observe().await?;
        let mut profiles = views.auth_profiles();
        let mut agents = views.agents();
        let mut dialogs = views.dialogs();
        let mut segments = views.segments();
        drop(views);
        assert!(profiles.next().await?.is_empty());
        assert!(agents.next().await?.is_empty());
        assert!(dialogs.next().await?.is_empty());
        assert!(segments.next().await?.is_empty());

        sdk.auth_profiles().add_codex("work").await?;
        assert_eq!(profiles.next().await?[0].name, "work");
        sdk.agents().add("writer", "work", "first").await?;
        assert_eq!(agents.next().await?["writer"].instructions, "first");
        let id = sdk.dialogs().create("writer").await?;
        assert_eq!(dialogs.next().await?[0].0, id);
        assert_eq!(segments.next().await?[&id].instructions, "first");
        sdk.agents().set_instructions("writer", "second").await?;
        assert_eq!(agents.next().await?["writer"].instructions, "second");
        sdk.segments()
            .set_model(id, Some("model-a".to_owned()))
            .await?;
        let active = segments.next().await?;
        assert_eq!(active[&id].instructions, "first");
        assert_eq!(active[&id].model.as_deref(), Some("model-a"));
        assert_eq!(active, &sdk.segments().get().await?);
        // An unrelated directory change must not produce a second copy.
        assert!(
            timeout(Duration::from_millis(50), dialogs.next())
                .await
                .is_err()
        );
        let other = sdk.dialogs().create("writer").await?;
        assert!(dialogs.next().await?.iter().any(|(d, _)| *d == other));
        machine.shutdown().await?;
        assert!(dialogs.next().await.is_err());
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn groups_describe_their_methods_even_after_shutdown() -> Result<()> {
    use meissa_sdk::machine::{Client, Machine, describe_group};

    let dir = tempfile::tempdir()?;
    let mut host = Machine::open(&dir.path().join("machine.db"))?;
    let mut machine: Client = host.client().await?;
    host.shutdown().await?;
    assert_eq!(machine.agents().describe(), describe_group("agents")?);
    assert_eq!(machine.segments().describe(), describe_group("segments")?);
    assert_eq!(machine.dialogs().describe(), describe_group("dialogs")?);
    assert_eq!(
        machine.auth_profiles().describe(),
        describe_group("auth_profiles")?
    );
    assert_eq!(machine.directory().describe(), describe_group("directory")?);
    Ok(())
}

//! Every check drives real processes through the public CLI or SDK.
mod common;
use anyhow::{Result, ensure};
use common::Spike;
use remote_control_spike::{Code, sdk::Meissa, window::Action};
use serde_json::json;

const SET: [&str; 2] = ["call", "setDraft"];

#[tokio::test]
async fn a_call_reaches_its_named_window_while_another_is_active() -> Result<()> {
    let spike = Spike::start().await?;
    let mut phone = spike.window("phone").await?;
    let mut laptop = spike.window("laptop").await?;
    laptop.enter("laptop text", "rev 1").await?;
    let list = spike.cli(&["remotes"]).await??;
    let active: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .filter(|w| w["active"] == true)
        .collect();
    ensure!(active.len() == 1 && active[0]["name"] == "laptop", "{list}");

    let args = r#"{"text":"Привет","rev":0}"#;
    spike
        .cli(&["remote", "phone", SET[0], SET[1], args])
        .await??;
    phone.wait_for("draft \"Привет\" rev 1").await?;
    assert_eq!(
        spike.draft("phone").await?,
        json!({ "text": "Привет", "rev": 1 })
    );
    assert_eq!(
        spike.draft("laptop").await?,
        json!({ "text": "laptop text", "rev": 1 })
    );
    Ok(())
}

#[tokio::test]
async fn catalogs_differ_and_follow_live_changes() -> Result<()> {
    let spike = Spike::start().await?;
    let _phone = spike.window("phone").await?;
    let mut laptop = spike.window("laptop").await?;
    let toggle = String::from("toggleSidebar");
    assert!(spike.methods("laptop").await?.contains(&toggle));
    assert!(!spike.methods("phone").await?.contains(&toggle));
    let call = ["remote", "laptop", "call", "toggleSidebar"];
    spike.cli(&call).await??;

    laptop
        .enter("/off toggleSidebar", "| state, setDraft")
        .await?;
    assert!(!spike.methods("laptop").await?.contains(&toggle));
    assert_eq!(
        spike.cli(&call).await?.unwrap_err().code,
        Code::UnknownAction
    );

    laptop
        .enter("/on toggleSidebar", "| state, setDraft, toggleSidebar")
        .await?;
    assert!(spike.methods("laptop").await?.contains(&toggle));
    spike.cli(&call).await??;
    let state = spike.cli(&["remote", "laptop", "call", "state"]).await??;
    assert_eq!(state["sidebar"], false);
    Ok(())
}

#[tokio::test]
async fn an_old_revision_cannot_overwrite_newer_typing() -> Result<()> {
    let spike = Spike::start().await?;
    let mut phone = spike.window("phone").await?;
    phone.enter("typed later", "rev 1").await?;
    let old = r#"{"text":"old translation","rev":0}"#;
    let error = spike
        .cli(&["remote", "phone", SET[0], SET[1], old])
        .await?
        .unwrap_err();
    assert_eq!(error.code, Code::Stale);
    let bad = spike
        .cli(&["remote", "phone", SET[0], SET[1], r#"{"text":"x"}"#])
        .await?;
    assert_eq!(bad.unwrap_err().code, Code::InvalidArgs);
    assert_eq!(spike.draft("phone").await?["text"], "typed later");
    Ok(())
}

#[tokio::test]
async fn closing_mid_call_reports_an_unknown_outcome_without_redirecting() -> Result<()> {
    let spike = Spike::start().await?;
    let mut phone = spike.window("phone").await?;
    let _laptop = spike.window("laptop").await?;
    phone.enter("/hold", "holding").await?;
    let meissa = Meissa::connect(&spike.socket()).await?;
    let pinned = meissa.remote("phone").await?;
    let args = json!({ "text": "lost", "rev": 0 });

    let call = pinned.call("setDraft", args.clone());
    let close = async {
        phone.wait_for("holding setDraft").await?;
        phone.kill().await
    };
    let (result, closed) = tokio::join!(call, close);
    closed?;
    assert_eq!(result.unwrap_err().code, Code::OutcomeUnknown);
    assert_eq!(spike.draft("laptop").await?["rev"], 0);

    // A new window with the same name must not inherit the old address.
    let _new_phone = spike.window("phone").await?;
    let error = pinned.call("setDraft", args).await.unwrap_err();
    assert_eq!(error.code, Code::UnknownTarget);
    assert_eq!(spike.draft("phone").await?["rev"], 0);
    Ok(())
}

#[tokio::test]
async fn cli_window_and_sdk_call_the_same_machine_action() -> Result<()> {
    let spike = Spike::start().await?;
    let mut phone = spike.window("phone").await?;
    let from_cli = spike.cli(&["machine", "call", "directory.get"]).await??;
    let meissa = Meissa::connect(&spike.socket()).await?;
    assert_eq!(
        meissa.machine().call("directory.get", json!({})).await?,
        from_cli
    );
    phone.enter("/machine directory.get", "\"trip\"").await?;
    Ok(())
}

#[tokio::test]
async fn overlapping_calls_get_their_own_replies() -> Result<()> {
    let spike = Spike::start().await?;
    let mut phone = spike.window("phone").await?;
    let _laptop = spike.window("laptop").await?;
    phone.enter("/hold", "holding").await?;
    let meissa = Meissa::connect(&spike.socket()).await?;
    let (slow, fast) = (
        meissa.remote("phone").await?,
        meissa.remote("laptop").await?,
    );
    let slow_call = slow.send(Action::ToggleKeyboard {});
    let rest = async {
        phone.wait_for("holding toggleKeyboard").await?;
        let fast = fast.state().await?;
        phone.enter("/release", "ran toggleKeyboard").await?;
        anyhow::Ok(fast)
    };
    let (slow, fast) = tokio::join!(slow_call, rest);
    slow?;
    assert_eq!(fast?.sidebar, Some(false));
    // A button in the window goes the same way.
    phone.enter("/press toggleKeyboard", "rev 0").await?;
    let state = meissa.remote("phone").await?.state().await?;
    assert_eq!(state.keyboard, Some(false));
    Ok(())
}

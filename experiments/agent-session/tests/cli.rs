use std::{
    io::Write,
    process::{Command, Stdio},
};

#[tokio::test]
async fn replay_then_new_segment_without_network() -> anyhow::Result<()> {
    let server = provider_tests::ClaudeServer::start().await?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_session-cli"))
        .arg("claude")
        .env("CLAUDE_CODE_EXECUTABLE", server.launcher())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"first\nsecond\n/new\nfirst\n/exit\nsecond\n")?;
    let output = tokio::task::spawn_blocking(move || child.wait_with_output()).await??;
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout)?, "привет\nagain\nпривет\n");
    assert_eq!(server.prompts(), ["first", "second", "first"]);
    Ok(())
}

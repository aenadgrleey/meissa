use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn replay_then_new_session_without_network() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_meissa"))
        .arg("claude")
        .env(
            "CLAUDE_CODE_EXECUTABLE",
            concat!(env!("CARGO_MANIFEST_DIR"), "/claude/tests/fixture.sh"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"first\nsecond\n/new\nfirst\n/exit\nsecond\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"one\ntwo\none\n");
}

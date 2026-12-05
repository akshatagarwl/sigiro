//! A client command whose stdout reader has gone away ends quietly instead of
//! panicking (#252).
#![cfg(unix)]

use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};

#[test]
fn a_client_command_with_a_closed_stdout_exits_without_a_panic() {
    // A pipe whose read end is closed before the command writes, as with
    // `sigiro status | true`. Nothing listens on the endpoint, so the command
    // answers fast with an "unreachable" report and writes it to stdout.
    let (reader, writer) = std::io::pipe().expect("pipe");
    drop(reader);
    let output = Command::new(env!("CARGO_BIN_EXE_sigiro"))
        .arg("status")
        .env("SIGIRO_ENDPOINT", "http://127.0.0.1:9")
        .env("SIGIRO_ACCESS_TOKEN", "unused")
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .expect("run sigiro status");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("panicked"), "sigiro panicked: {stderr}");
    assert_eq!(
        output.status.signal(),
        Some(libc::SIGPIPE),
        "expected the default SIGPIPE exit, got {:?}; stderr: {stderr}",
        output.status
    );
}

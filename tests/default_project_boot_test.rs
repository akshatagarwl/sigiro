//! A local server whose default project cannot open refuses to start, instead
//! of reporting ready while every query and ingest fails (#155). A file where
//! the project directory belongs makes initialization fail without depending
//! on downloads or permissions.
#![allow(clippy::disallowed_methods)]

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn a_local_default_project_that_cannot_open_refuses_to_serve() {
    let data_dir = tempfile::tempdir().expect("temp data dir");
    std::fs::write(data_dir.path().join("default"), b"not a directory").unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_sigiro"))
        .arg("serve")
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", std::env::var("HOME").unwrap_or_default())
        .env("SIGIRO_DATA_DIR", data_dir.path())
        .env("SIGIRO_BIND", "127.0.0.1")
        .env("SIGIRO_HTTP_PORT", "0")
        .env("SIGIRO_OTLP_HTTP_PORT", "0")
        .env("SIGIRO_GRPC_PORT", "0")
        .env("SIGIRO_QUACK_PORT", "0")
        .env("OTEL_EXPORTER_OTLP_ENDPOINT", "")
        .env("RUST_LOG", "error")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sigiro serve");

    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            child.kill().ok();
            panic!("sigiro serve kept running with a broken default project");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(!status.success(), "serve must exit non-zero");
    assert!(
        stderr.contains("default project init failed"),
        "stderr must name the cause:\n{stderr}"
    );
}

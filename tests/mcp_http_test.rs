//! `sigiro serve` answers MCP at `/mcp` over Streamable HTTP: stateless
//! JSON-RPC requests with no session, tool errors the agent can read, and
//! only loopback `Host` headers in open mode. `sigiro mcp`, the stdio
//! adapter it replaced, says where to connect instead.
#![allow(clippy::disallowed_methods)]

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct Server {
    child: Child,
    url: String,
    _data_dir: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("free port")
        .port()
}

async fn serve() -> Server {
    let data_dir = tempfile::tempdir().expect("temp data dir");
    let port = free_port();
    let child = Command::new(env!("CARGO_BIN_EXE_sigiro"))
        .arg("serve")
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", std::env::var("HOME").unwrap_or_default())
        .env("SIGIRO_DATA_DIR", data_dir.path())
        .env("SIGIRO_BIND", "127.0.0.1")
        .env("SIGIRO_HTTP_PORT", port.to_string())
        .env("SIGIRO_OTLP_HTTP_PORT", "0")
        .env("SIGIRO_GRPC_PORT", "0")
        .env("SIGIRO_QUACK_PORT", "0")
        .env("SIGIRO_AGENT_LOGS", "off")
        .env("OTEL_EXPORTER_OTLP_ENDPOINT", "")
        .env("RUST_LOG", "error")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn sigiro serve");
    let server = Server {
        child,
        url: format!("http://127.0.0.1:{port}"),
        _data_dir: data_dir,
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    let client = reqwest::Client::new();
    loop {
        let ready = client
            .get(format!("{}/health", server.url))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success());
        if ready {
            return server;
        }
        assert!(Instant::now() < deadline, "sigiro serve never became ready");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// One JSON-RPC request to `/mcp`, with the given `Host` header.
async fn rpc(server: &Server, host: &str, method: &str, params: Value) -> (u16, Value) {
    let response = reqwest::Client::new()
        .post(format!("{}/mcp", server.url))
        .header("host", host)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
        .send()
        .await
        .expect("request /mcp");
    let status = response.status().as_u16();
    let body = response.json().await.unwrap_or(Value::Null);
    (status, body)
}

async fn call(server: &Server, tool: &str, arguments: Value) -> Value {
    let (status, body) = rpc(
        server,
        "localhost",
        "tools/call",
        json!({"name": tool, "arguments": arguments}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    body["result"].clone()
}

#[tokio::test]
async fn serve_answers_mcp_over_http() {
    let server = serve().await;

    let (status, init) = rpc(
        &server,
        "localhost",
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}
        }),
    )
    .await;
    assert_eq!(status, 200, "{init}");
    assert_eq!(init["result"]["serverInfo"]["name"], "sigiro");

    let (_, list) = rpc(&server, "localhost", "tools/list", json!({})).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for tool in [
        "list_services",
        "describe_service",
        "search_agent_logs",
        "run_query",
    ] {
        assert!(names.contains(&tool), "{tool} missing from {names:?}");
    }

    let answer = call(&server, "run_query", json!({"sql": "SELECT 42 AS answer"})).await;
    assert_eq!(answer["isError"], false, "{answer}");
    let rows: Value =
        serde_json::from_str(answer["content"][0]["text"].as_str().expect("text")).expect("rows");
    assert_eq!(rows, json!([{"answer": 42}]));

    let refused = call(&server, "run_query", json!({"sql": "DROP TABLE x"})).await;
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(
        refused["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("query rejected")),
        "{refused}"
    );

    let unknown = call(&server, "describe_service", json!({"service": "nope"})).await;
    assert_eq!(unknown["isError"], true, "{unknown}");
}

#[tokio::test]
async fn open_mode_refuses_a_rebound_host() {
    let server = serve().await;
    let (status, _) = rpc(&server, "attacker.example", "tools/list", json!({})).await;
    assert_eq!(status, 403);
}

#[test]
fn sigiro_mcp_points_at_the_endpoint() {
    let output = Command::new(env!("CARGO_BIN_EXE_sigiro"))
        .arg("mcp")
        .env("OTEL_EXPORTER_OTLP_ENDPOINT", "")
        .stdin(Stdio::null())
        .output()
        .expect("run sigiro mcp");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("http://localhost:9999/mcp"), "{stderr}");
}

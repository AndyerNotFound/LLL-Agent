#[path = "support/network_server.rs"]
mod network_server;

use network_server::{MockServer, Reply};
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

struct ConfigFile(PathBuf);

impl ConfigFile {
    fn new(config: Value) -> Self {
        let path = std::env::temp_dir().join(format!(
            "lll-agent-test-{}-{:016x}.json",
            std::process::id(),
            fastrand::u64(..)
        ));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("create test config");
        serde_json::to_writer(&mut file, &config).expect("write test config");
        Self(path)
    }
}

impl Drop for ConfigFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_lll-agent"))
}

#[test]
fn prints_default_network_settings() {
    let output = cli().arg("--print-default-config").output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let settings: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(settings["network"]["io"]["worker_threads"], 2);
    assert_eq!(settings["network"]["io"]["upload_buffer_bytes"], 16384);
    assert_eq!(settings["network"]["io"]["download_buffer_bytes"], 16384);
    assert_eq!(settings["network"]["strict_security"], true);
    assert_eq!(settings["stream_request"], true);
    assert_eq!(settings["stream_response"], true);
}

#[test]
fn buffered_upload_accepts_piped_prompt_and_json_fallback_once() {
    let server = MockServer::spawn(|_, _| {
        Reply::with_headers(
            200,
            &[("content-type", "application/json")],
            br#"{"choices":[{"message":{"content":"hello from CLI"}}]}"#,
        )
    });
    let config = ConfigFile::new(json!({
        "base_url": server.url("/v1"),
        "model": "test-model",
        "api_key_env": null,
        "network": { "trusted_http_hosts": ["127.0.0.1"], "io": {"worker_threads": 1} },
    }));
    let mut child = cli()
        .arg("--config")
        .arg(&config.0)
        .arg("--buffered-request")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"my prompt\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    assert_eq!(output.stdout, b"hello from CLI\n");
    assert!(output.stderr.is_empty());

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.origin_target(), "/v1/chat/completions");
    assert!(request.header("content-length").is_some());
    assert!(request.header("transfer-encoding").is_none());
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["stream"], true);
    assert_eq!(body["messages"][0]["content"], "my prompt\n");
}

#[test]
fn default_cli_upload_is_chunked_and_prints_before_the_stream_finishes() {
    let (release, gate) = mpsc::channel();
    let gate = Arc::new(Mutex::new(gate));
    let server = MockServer::spawn(move |_, _| {
        Reply::gated(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n",
            b"data: {\"choices\":[{\"delta\":{\"content\":\" second\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            gate.clone(),
        )
    });
    let config = ConfigFile::new(json!({
        "base_url": server.url("/v1"),
        "model": "test-model",
        "api_key_env": null,
        "network": {
            "trusted_http_hosts": ["127.0.0.1"],
            "io": {"upload_buffer_bytes": 16, "download_buffer_bytes": 3},
            "limits": {"request_timeout_millis": 4_000, "total_timeout_millis": 4_000}
        },
    }));
    let mut child = cli()
        .arg("--config")
        .arg(&config.0)
        .arg("real streaming")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (early, seen) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut first = [0; 5];
        let prefix = stdout.read_exact(&mut first).map(|()| first);
        let _ = early.send(prefix);
        let mut tail = Vec::new();
        stdout.read_to_end(&mut tail).unwrap();
        tail
    });
    let prefix = seen.recv_timeout(Duration::from_secs(3));
    let _ = release.send(());
    let result = child.wait_with_output().unwrap();
    let tail = reader.join().unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    assert_eq!(
        &prefix
            .expect("stdout should arrive before release")
            .unwrap(),
        b"first"
    );
    assert_eq!(tail, b" second\n");
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].header("transfer-encoding"), Some("chunked"));
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["stream"], true);
    assert_eq!(body["messages"][0]["content"], "real streaming");
}

#[test]
fn providers_config_feeds_the_generic_pipeline() {
    let server = MockServer::spawn(|_, _| {
        Reply::with_headers(
            200,
            &[("content-type", "application/json")],
            br#"{"choices":[{"message":{"role":"assistant","content":"provider answer"},"finish_reason":"stop"}]}"#,
        )
    });
    let config = ConfigFile::new(json!({
        "default_route": "default",
        "providers": [{
            "id": "p",
            "protocol": "openai_chat",
            "base_url": server.url("/v1"),
            "keys": [{"id": "k", "secret": {"source": "none"}}]
        }],
        "routes": {"default": {"candidates": [{"provider": "p", "model": "fixture"}]}},
        "network": {"strict_security": true, "trusted_http_hosts": ["127.0.0.1"]}
    }));
    let output = cli()
        .arg("--providers")
        .arg(&config.0)
        .arg("hello")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        "provider answer"
    );
    assert_eq!(server.hits(), 1);
}

#[test]
fn mcp_config_adds_the_background_query_tool_to_the_endpoint_tools() {
    let server = MockServer::spawn(|_, _| {
        Reply::with_headers(
            200,
            &[("content-type", "application/json")],
            br#"{"choices":[{"message":{"content":"mcp answer"}}]}"#,
        )
    });
    let config = ConfigFile::new(json!({
        "base_url": server.url("/v1"),
        "model": "test-model",
        "api_key_env": null,
        "network": { "trusted_http_hosts": ["127.0.0.1"], "io": {"worker_threads": 1} },
    }));
    // An empty server map still selects MCP: the document loads, so the CLI adds the
    // background read tool on top of the endpoint tools.
    let mcp = ConfigFile::new(json!({"servers": {}}));
    let output = cli()
        .arg("--config")
        .arg(&config.0)
        .arg("--mcp-config")
        .arg(&mcp.0)
        .arg("hello")
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    assert_eq!(output.stdout, b"mcp answer\n");
    assert_eq!(server.hits(), 1);

    let body: Value = serde_json::from_slice(&server.requests()[0].body).unwrap();
    let names: Vec<&str> = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool.pointer("/function/name"))
        .filter_map(Value::as_str)
        .collect();
    assert!(names.contains(&"query_task"));
    assert!(names.contains(&"calc"));
    assert!(names.contains(&"control_sub_agent"));
}

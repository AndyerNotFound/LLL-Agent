//! The real CLI binary reaches loopback proxies only; no external API is called.
#[path = "support/network_server.rs"]
mod network_server;

use network_server::{MockServer, Reply};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::{Command, Output};

struct Fixture(PathBuf);
impl Fixture {
    fn new(proxy: &MockServer) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "lll-cli-network-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("providers.json");
        let cfg = json!({"providers":[{"id":"p","protocol":"openai_chat",
            "base_url":"http://configured.invalid/v1",
            "proxy":{"mode":"proxy","url":proxy.base_url()},
            "keys":[{"id":"k","secret":{"source":"none"}}]}],
            "routes":{"default":{"candidates":[{"provider":"p","model":"fixture"}]}},
            "network":{"strict_security":true,"trusted_http_hosts":["configured.invalid","127.0.0.1"]}});
        std::fs::write(&path, serde_json::to_vec(&cfg).unwrap()).unwrap();
        Self(path)
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_lll-agent"))
            .arg("--config")
            .arg(&self.0)
            .args(args)
            .output()
            .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}
fn success(output: &Output) {
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn confirmed_probe_uses_its_network_proxy_once_without_tools_or_response_echo() {
    let proxy = MockServer::spawn(|_, _| {
        Reply::text(
            200,
            r#"{"choices":[{"message":{"role":"assistant","content":"upstream-content-not-for-probe-output"},"finish_reason":"stop"}]}"#,
        )
    });
    let cfg = Fixture::new(&proxy);
    let result = cfg.run(&["providers", "test", "--id", "p", "--confirm-cost"]);
    success(&result);
    assert!(
        !String::from_utf8_lossy(&result.stdout).contains("upstream-content-not-for-probe-output")
    );
    let requests = proxy.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].is_absolute_form());
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert!(body.get("tools").is_none());
    assert_eq!(body["stream"], false);
}

#[test]
fn streamed_cli_output_is_not_printed_a_second_time_on_completion() {
    let proxy = MockServer::spawn(|_, _| {
        Reply::with_headers(200,&[("content-type","text/event-stream")],
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
    });
    let cfg = Fixture::new(&proxy);
    let result = cfg.run(&["run", "--stream", "Hello"]);
    success(&result);
    assert_eq!(String::from_utf8(result.stdout).unwrap().trim(), "hello");
    assert_eq!(proxy.hits(), 1);
}

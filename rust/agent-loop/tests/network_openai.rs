//! Real-wire model adapter coverage: shared policy and a single retry owner.
#[path = "support/network_server.rs"]
mod network_server;

use lll_agent_loop::network::{
    Method, ModuleConfig, NetworkClient, NetworkConfig, NetworkErrorKind, NetworkRequest,
    ProxyRoute, RetryErrorKind,
};
use lll_agent_loop::openai::OpenAiCompatibleClient;
use lll_agent_loop::{AgentConfig, AgentRuntime, CancellationToken, RunStatus, ToolRegistry};
use network_server::{closed_addr, MockServer, Reply};
use std::sync::Arc;
use std::time::Duration;

const COMPLETION: &str = r#"{"choices":[{"message":{"content":"network-ok"}}]}"#;

fn settings() -> AgentConfig {
    let mut config = AgentConfig {
        max_retries: 9,
        retry_backoff_millis: 1,
        ..AgentConfig::default()
    };
    let retry = &mut config.network.modules.get_mut("model").unwrap().retry;
    retry.initial_interval_millis = 5;
    retry.max_interval_millis = 5;
    retry.jitter = false;
    config
}

#[test]
fn model_post_failure_is_not_replayed_by_the_outer_agent_loop_or_logged_verbatim() {
    let server = MockServer::spawn(|_, _| Reply::text(503, "server echoed a-canary-api-key"));
    let model = OpenAiCompatibleClient::new(
        &server.url("/v1"),
        Some("a-canary-api-key".into()),
        None,
        Duration::from_secs(2),
    )
    .unwrap();
    let runtime = AgentRuntime::new(settings(), Arc::new(model), ToolRegistry::new());
    let result = runtime
        .new_loop("session", "main", 0, true)
        .run(Some("hello"));
    assert_eq!(result.status, RunStatus::Error);
    assert_eq!(result.retries, 0);
    assert!(!result.error.unwrap().contains("a-canary-api-key"));
    assert_eq!(server.quiet(Duration::from_millis(100)), 1);
}

#[test]
fn opted_in_model_retries_use_one_stable_key_and_one_budget() {
    let server = MockServer::spawn(|_, index| match index {
        0 => Reply::status(429),
        1 => Reply::status(503),
        _ => Reply::text(200, COMPLETION),
    });
    let model = OpenAiCompatibleClient::new(&server.url("/v1"), None, None, Duration::from_secs(2))
        .unwrap()
        .with_server_idempotency(true);
    let runtime = AgentRuntime::new(settings(), Arc::new(model), ToolRegistry::new());
    let result = runtime
        .new_loop("session", "main", 0, true)
        .run(Some("hello"));
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.output, "network-ok");
    assert_eq!(result.retries, 2);
    let seen = server.requests();
    assert_eq!(seen.len(), 3);
    let key = seen[0]
        .header("idempotency-key")
        .expect("provider opted in");
    for request in &seen {
        assert_eq!(request.header("idempotency-key"), Some(key));
        assert_eq!(request.body, seen[0].body);
    }
}

#[test]
fn model_uses_its_registered_proxy_and_live_host_security_state() {
    let proxy = MockServer::spawn(|_, _| Reply::text(200, COMPLETION));
    let mut config = settings();
    let provider = ModuleConfig {
        proxy: Some(ProxyRoute::Proxy {
            url: proxy.url("/"),
            username: None,
            password: None,
        }),
        ..ModuleConfig::agent()
    };
    config.network.modules.insert("provider".into(), provider);
    let model = OpenAiCompatibleClient::new(
        "http://model.invalid/v1",
        None,
        None,
        Duration::from_secs(2),
    )
    .unwrap()
    .with_module("provider");
    let runtime = AgentRuntime::new(config, Arc::new(model), ToolRegistry::new());
    runtime.security_mode().set_enabled(true);
    let denied = runtime
        .new_loop("session", "blocked", 0, true)
        .run(Some("hello"));
    assert_eq!(denied.status, RunStatus::Error);
    assert_eq!(proxy.hits(), 0);
    runtime.security_mode().set_enabled(false);
    let allowed = runtime
        .new_loop("session", "allowed", 0, true)
        .run(Some("hello"));
    assert_eq!(allowed.status, RunStatus::Completed);
    assert_eq!(proxy.hits(), 1);
    assert_eq!(
        proxy.requests()[0].target,
        "http://model.invalid/v1/chat/completions"
    );
}

#[test]
fn failure_after_post_redirect_does_not_prove_the_original_post_was_unsent() {
    let unreachable = closed_addr();
    let location = format!("http://{unreachable}/result");
    let server = MockServer::spawn(move |_, _| Reply::redirect(303, &location));
    let network = NetworkClient::new(settings().network).unwrap();
    let request = NetworkRequest::new(Method::POST, &server.url("/apply"))
        .unwrap()
        .json(&["execute-once"])
        .unwrap();
    let error = network
        .agent_module("model")
        .unwrap()
        .execute(request, &CancellationToken::default())
        .unwrap_err();
    assert_eq!(error.attempts, 1);
    assert_eq!(server.quiet(Duration::from_millis(100)), 1);
}

#[test]
fn proxy_connect_authentication_failure_is_never_retried() {
    let proxy = MockServer::spawn(|_, _| Reply::status(407));
    let mut config = NetworkConfig::default();
    let module = config.modules.get_mut("model").unwrap();
    module.proxy = Some(ProxyRoute::Proxy {
        url: proxy.url("/"),
        username: None,
        password: None,
    });
    module.retry.retry_errors = vec![
        RetryErrorKind::Connect,
        RetryErrorKind::Proxy,
        RetryErrorKind::Connection,
    ];
    let network = NetworkClient::new(config).unwrap();
    let request = NetworkRequest::new(Method::GET, "https://no-dns-lookup.invalid/").unwrap();
    let error = network
        .agent_module("model")
        .unwrap()
        .execute(request, &CancellationToken::default())
        .unwrap_err();
    assert_eq!(error.kind, NetworkErrorKind::ProxyRejected);
    assert_eq!(error.attempts, 1);
    assert_eq!(proxy.quiet(Duration::from_millis(100)), 1);
}

#[test]
fn non_utf8_error_page_does_not_hide_authentication_status() {
    let server = MockServer::spawn(|_, _| Reply::bytes(401, &[0xff, 0xfe]));
    let model = OpenAiCompatibleClient::new(&server.url("/v1"), None, None, Duration::from_secs(2))
        .unwrap();
    let runtime = AgentRuntime::new(settings(), Arc::new(model), ToolRegistry::new());
    let result = runtime
        .new_loop("session", "main", 0, true)
        .run(Some("hello"));
    assert_eq!(result.status, RunStatus::Error);
    assert!(result.error.unwrap().contains("401"));
    assert_eq!(server.hits(), 1);
}

#[test]
fn per_attempt_timeout_does_not_consume_the_entire_retry_budget() {
    let server = MockServer::spawn(|_, _| {
        std::thread::sleep(Duration::from_millis(200));
        Reply::text(200, "late")
    });
    let mut config = settings().network;
    config.limits.request_timeout_millis = 250;
    config.limits.total_timeout_millis = 1_000;
    config.modules.get_mut("model").unwrap().retry.max_retries = 2;
    let module = NetworkClient::new(config)
        .unwrap()
        .agent_module("model")
        .unwrap();
    let mut request = NetworkRequest::new(Method::GET, &server.url("/slow")).unwrap();
    request.timeout = Some(Duration::from_millis(30));
    let error = module
        .execute(request, &CancellationToken::default())
        .unwrap_err();
    assert_eq!(error.kind, NetworkErrorKind::Timeout);
    assert_eq!(
        error.attempts, 3,
        "per-attempt timeouts leave the total budget available"
    );
}

#[test]
fn interrupted_model_stream_never_commits_partial_text_or_a_complete_looking_tool_call() {
    let stream = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"echo","arguments":"{\"text\":\"run\"}"}}]}}]}"#,
        "\n\n",
    );
    let server = MockServer::spawn(move |_, _| {
        Reply::with_headers(
            200,
            &[("content-type", "text/event-stream")],
            stream.as_bytes(),
        )
    });
    let model = OpenAiCompatibleClient::new(&server.url("/v1"), None, None, Duration::from_secs(2))
        .unwrap()
        .with_streaming_response(true)
        .with_streaming_request(true)
        .with_server_idempotency(true);
    let tools = ToolRegistry::new();
    tools.register(lll_agent_loop::tools::EchoTool);
    let runtime = AgentRuntime::new(settings(), Arc::new(model), tools);
    let mut agent = runtime.new_loop("session", "main", 0, true);
    let mut visible = String::new();
    let result = agent.run_with_deltas(Some("hello"), &mut |delta| {
        visible.push_str(delta);
        Ok(())
    });
    assert_eq!(visible, "partial");
    assert_eq!(result.status, RunStatus::Error);
    assert!(result.error.unwrap().contains("ended before completion"));
    assert_eq!(agent.messages().len(), 1);
    assert_eq!(server.requests().len(), 1);
}

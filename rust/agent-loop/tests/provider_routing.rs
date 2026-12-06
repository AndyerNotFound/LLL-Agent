//! End-to-end provider routing tests use loopback mocks only, never real keys.
#[path = "support/network_server.rs"]
mod network_server;

use lll_agent_loop::inbox::{TakeKind, TakeOutcome};
use lll_agent_loop::model::{CacheHint, ModelClient, ModelContext};
use lll_agent_loop::network::{NetworkClient, ProxyRoute};
use lll_agent_loop::providers::{ProviderRouter, ProvidersConfig};
use lll_agent_loop::{
    AgentConfig, AgentRuntime, CancellationToken, GenericAgent, Message, RunStatus, ToolRegistry,
};
use network_server::{closed_addr, MockServer, Reply};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ANSWER: &str = r#"{"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":2,"completion_tokens":1}}"#;

fn provider(id: &str, base: String, keys: &[&str]) -> Value {
    json!({"id":id,"protocol":"openai_chat","base_url":base,"keys":keys.iter().enumerate().map(|(index,key)|
        json!({"id":format!("k{index}"),"secret":{"source":"inline","value":key}})).collect::<Vec<_>>()})
}

fn settings(providers: Vec<Value>, candidates: Vec<Value>) -> ProvidersConfig {
    let mut cfg: ProvidersConfig = serde_json::from_value(
        json!({"providers":providers,"routes":{"default":{"candidates":candidates}}}),
    )
    .unwrap();
    cfg.network.strict_security = true;
    cfg.network.trusted_http_hosts = vec!["127.0.0.1".into()];
    cfg
}

fn bind(cfg: ProvidersConfig) -> (ProviderRouter, AgentConfig, NetworkClient) {
    let router = ProviderRouter::new(cfg, Path::new(".")).unwrap();
    let mut config = AgentConfig {
        model: "default".into(),
        ..AgentConfig::default()
    };
    router.apply_network(&mut config).unwrap();
    let network = NetworkClient::new(config.network.clone()).unwrap();
    (router, config, network)
}

fn call(
    router: &ProviderRouter,
    config: &AgentConfig,
    network: &NetworkClient,
) -> Result<lll_agent_loop::ModelCompletion, lll_agent_loop::ModelFailure> {
    router.complete_with_context(
        &[Message::user("hello")],
        &[],
        config,
        &ModelContext {
            network: Some(network),
            cancellation: &CancellationToken::default(),
            cache: None,
        },
    )
}

#[test]
fn authentication_rejection_disables_only_one_key_and_does_not_leak_error_bodies() {
    let server = MockServer::spawn(|request, _| {
        if request.header("authorization") == Some("Bearer bad-fixture-key") {
            Reply::text(401, "echoed bad-fixture-key")
        } else {
            Reply::text(200, ANSWER)
        }
    });
    let (router, config, network) = bind(settings(
        vec![provider(
            "p",
            server.url("/v1"),
            &["bad-fixture-key", "good-fixture-key"],
        )],
        vec![json!({"provider":"p","model":"configured-model"})],
    ));
    let first = call(&router, &config, &network).unwrap();
    assert_eq!(first.reply.message.content.as_deref(), Some("ok"));
    assert_eq!(first.retries, 1);
    assert_eq!(call(&router, &config, &network).unwrap().retries, 0);
    assert_eq!(server.hits(), 3);
    let health = router.health().unwrap();
    assert_eq!(
        health["providers"][0]["keys"][0]["credential_rejected"],
        true
    );
    assert_eq!(
        health["providers"][0]["keys"][1]["credential_rejected"],
        false
    );
    assert_eq!(health["providers"][0]["keys"][1]["in_flight"], 0);
    assert!(!health.to_string().contains("fixture-key"));
}

#[test]
fn rate_limit_can_fail_over_only_to_an_explicitly_listed_different_protocol() {
    let primary = MockServer::spawn(|_, _| {
        Reply::with_headers(429, &[("retry-after", "120")], b"private upstream error")
    });
    let backup = MockServer::spawn(|_, _| {
        Reply::text(
            200,
            r#"{"role":"assistant","content":[{"type":"text","text":"native-backup"}],"stop_reason":"end_turn","usage":{"input_tokens":3,"output_tokens":2}}"#,
        )
    });
    let mut secondary = provider("backup", backup.url("/v1"), &["backup-fixture"]);
    secondary["protocol"] = json!("anthropic");
    let (router, config, network) = bind(settings(
        vec![
            provider("primary", primary.url("/v1"), &["primary-fixture"]),
            secondary,
        ],
        vec![
            json!({"provider":"primary","model":"primary-model","priority":10}),
            json!({"provider":"backup","model":"backup-model","priority":0}),
        ],
    ));
    let result = call(&router, &config, &network).unwrap();
    assert_eq!(
        result.reply.message.content.as_deref(),
        Some("native-backup")
    );
    assert_eq!(result.retries, 1);
    let requests = backup.requests();
    assert_eq!(requests[0].origin_target(), "/v1/messages");
    assert_eq!(requests[0].header("x-api-key"), Some("backup-fixture"));
    assert_ne!(
        requests[0].header("authorization"),
        Some("Bearer primary-fixture")
    );
    assert!(
        router.health().unwrap()["providers"][0]["keys"][0]["cooldown_millis"]
            .as_u64()
            .unwrap()
            > 110_000
    );
}

#[test]
fn ambiguous_upstream_failure_is_not_replayed_by_router_or_outer_agent_loop() {
    let primary = MockServer::spawn(|_, _| Reply::text(503, "echoed-fixture-secret"));
    let backup = MockServer::spawn(|_, _| Reply::text(200, ANSWER));
    let cfg = settings(
        vec![
            provider("p", primary.url("/v1"), &["key-one"]),
            provider("b", backup.url("/v1"), &["key-two"]),
        ],
        vec![
            json!({"provider":"p","model":"m"}),
            json!({"provider":"b","model":"m"}),
        ],
    );
    let (router, mut config, _) = bind(cfg);
    config.max_retries = 9;
    let runtime = AgentRuntime::new(config, Arc::new(router), ToolRegistry::new());
    let result = runtime.new_loop("s", "main", 0, true).run(Some("hello"));
    assert_eq!(result.status, RunStatus::Error);
    assert_eq!(result.retries, 0);
    assert!(!result.error.unwrap().contains("echoed-fixture-secret"));
    assert_eq!(primary.quiet(Duration::from_millis(50)), 1);
    assert_eq!(backup.hits(), 0);
}

#[test]
fn unlisted_providers_never_receive_requests_and_total_attempt_cap_is_global() {
    let first = MockServer::spawn(|_, _| Reply::status(401));
    let unlisted = MockServer::spawn(|_, _| Reply::text(200, ANSWER));
    let mut cfg = settings(
        vec![
            provider("p", first.url("/v1"), &["one", "two"]),
            provider("u", unlisted.url("/v1"), &["three"]),
        ],
        vec![json!({"provider":"p","model":"m"})],
    );
    cfg.routes.get_mut("default").unwrap().max_attempts = 1;
    let (router, config, network) = bind(cfg);
    let error = call(&router, &config, &network).err().unwrap();
    assert_eq!(error.retries, 0);
    assert_eq!(first.hits(), 1);
    assert_eq!(unlisted.hits(), 0);
}

#[test]
fn per_key_proxies_are_isolated_and_credentials_are_not_forwarded_between_them() {
    let proxy_a = MockServer::spawn(|_, _| Reply::status(401));
    let proxy_b = MockServer::spawn(|_, _| Reply::text(200, ANSWER));
    let mut cfg = settings(
        vec![provider(
            "p",
            "http://upstream.invalid/v1".into(),
            &["key-a", "key-b"],
        )],
        vec![json!({"provider":"p","model":"m"})],
    );
    cfg.network.trusted_http_hosts = vec!["upstream.invalid".into(), "127.0.0.1".into()];
    for (key, proxy) in cfg.providers[0].keys.iter_mut().zip([&proxy_a, &proxy_b]) {
        key.proxy = Some(ProxyRoute::Proxy {
            url: proxy.base_url(),
            username: None,
            password: None,
        });
    }
    let (router, config, network) = bind(cfg);
    assert!(call(&router, &config, &network).is_ok());
    let a = proxy_a.requests();
    let b = proxy_b.requests();
    assert_eq!(a.len(), 1);
    assert_eq!(b.len(), 1);
    assert!(a[0].is_absolute_form());
    assert_eq!(a[0].header("authorization"), Some("Bearer key-a"));
    assert_eq!(b[0].header("authorization"), Some("Bearer key-b"));
}

#[test]
fn dead_proxy_never_causes_implicit_direct_or_cross_provider_fallback() {
    let direct = MockServer::spawn(|_, _| Reply::text(200, ANSWER));
    let backup = MockServer::spawn(|_, _| Reply::text(200, ANSWER));
    let mut cfg = settings(
        vec![
            provider("p", direct.url("/v1"), &["one"]),
            provider("b", backup.url("/v1"), &["two"]),
        ],
        vec![
            json!({"provider":"p","model":"m"}),
            json!({"provider":"b","model":"m"}),
        ],
    );
    cfg.providers[0].proxy = Some(ProxyRoute::Proxy {
        url: format!("http://{}", closed_addr()),
        username: None,
        password: None,
    });
    let (router, config, network) = bind(cfg);
    assert!(call(&router, &config, &network).is_err());
    assert_eq!(direct.hits(), 0);
    assert_eq!(backup.hits(), 0);
}

#[test]
fn round_robin_selects_keys_for_new_requests_without_executing_retries() {
    let server = MockServer::spawn(|_, _| Reply::text(200, ANSWER));
    let mut cfg = settings(
        vec![provider("p", server.url("/v1"), &["one", "two"])],
        vec![json!({"provider":"p","model":"m"})],
    );
    cfg.routes.get_mut("default").unwrap().strategy =
        lll_agent_loop::providers::SelectionStrategy::RoundRobin;
    let (router, config, network) = bind(cfg);
    for _ in 0..4 {
        assert_eq!(call(&router, &config, &network).unwrap().retries, 0);
    }
    let requests = server.requests();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.header("authorization") == Some("Bearer one"))
            .count(),
        2
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.header("authorization") == Some("Bearer two"))
            .count(),
        2
    );
}

#[test]
fn one_cache_epoch_stays_on_one_key_until_the_next_epoch() {
    let server = MockServer::spawn(|_, _| Reply::text(200, ANSWER));
    let mut cfg = settings(
        vec![provider("p", server.url("/v1"), &["one", "two"])],
        vec![json!({"provider":"p","model":"m"})],
    );
    cfg.routes.get_mut("default").unwrap().strategy =
        lll_agent_loop::providers::SelectionStrategy::RoundRobin;
    let (router, config, network) = bind(cfg);
    let call_with_epoch = |epoch: u64| {
        router
            .complete_with_context(
                &[Message::user("hello")],
                &[],
                &config,
                &ModelContext {
                    network: Some(&network),
                    cancellation: &CancellationToken::default(),
                    cache: Some(CacheHint {
                        key: "conversation",
                        epoch,
                    }),
                },
            )
            .unwrap();
    };
    call_with_epoch(7);
    call_with_epoch(7);
    call_with_epoch(8);
    let requests = server.requests();
    let keys: Vec<&str> = requests
        .iter()
        .map(|request| request.header("authorization").unwrap_or_default())
        .collect();
    assert_eq!(keys, ["Bearer one", "Bearer one", "Bearer two"]);
}

#[test]
fn shared_quota_cooldown_skips_other_keys_in_the_same_group() {
    let limited =
        MockServer::spawn(|_, _| Reply::with_headers(429, &[("retry-after", "120")], b"limited"));
    let backup = MockServer::spawn(|_, _| Reply::text(200, ANSWER));
    let mut cfg = settings(
        vec![
            provider("p", limited.url("/v1"), &["one", "two"]),
            provider("b", backup.url("/v1"), &["three"]),
        ],
        vec![
            json!({"provider":"p","model":"m","priority":10}),
            json!({"provider":"b","model":"m"}),
        ],
    );
    for key in &mut cfg.providers[0].keys {
        key.rate_limit_group = Some("shared-project".into());
    }
    let (router, config, network) = bind(cfg);
    assert!(call(&router, &config, &network).is_ok());
    assert_eq!(limited.hits(), 1);
    assert_eq!(backup.hits(), 1);
}

#[test]
fn strict_security_toggle_is_shared_with_an_already_built_router() {
    let server = MockServer::spawn(|_, _| Reply::text(200, ANSWER));
    let mut cfg = settings(
        vec![provider("p", server.url("/v1"), &["one"])],
        vec![json!({"provider":"p","model":"m"})],
    );
    cfg.network.trusted_http_hosts.clear();
    let (router, config, network) = bind(cfg);
    assert!(call(&router, &config, &network).is_err());
    assert_eq!(server.hits(), 0);
    network.security_mode().set_enabled(false);
    assert!(call(&router, &config, &network).is_ok());
    assert_eq!(server.hits(), 1);
}

#[test]
fn cancelled_calls_never_send_and_reservations_do_not_leak() {
    let server = MockServer::spawn(|_, _| Reply::text(200, ANSWER));
    let (router, config, network) = bind(settings(
        vec![provider("p", server.url("/v1"), &["one"])],
        vec![json!({"provider":"p","model":"m"})],
    ));
    let cancellation = CancellationToken::default();
    cancellation.cancel();
    assert!(router
        .complete_with_context(
            &[Message::user("hello")],
            &[],
            &config,
            &ModelContext {
                network: Some(&network),
                cancellation: &cancellation,
                cache: None,
            }
        )
        .is_err());
    assert_eq!(server.hits(), 0);
    assert_eq!(
        router.health().unwrap()["providers"][0]["keys"][0]["in_flight"],
        0
    );
}

#[test]
fn truncated_stream_keeps_partial_output_but_never_switches_provider() {
    let primary = MockServer::spawn(|_, _| {
        Reply::with_headers(
            200,
            &[("content-type", "text/event-stream")],
            b"data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
        )
    });
    let backup = MockServer::spawn(|_, _| Reply::text(200, ANSWER));
    let cfg = settings(
        vec![
            provider("p", primary.url("/v1"), &["one"]),
            provider("b", backup.url("/v1"), &["two"]),
        ],
        vec![
            json!({"provider":"p","model":"m"}),
            json!({"provider":"b","model":"m"}),
        ],
    );
    let (router, config, _) = bind(cfg);
    let output = Arc::new(Mutex::new(String::new()));
    let rendered = output.clone();
    let runtime = AgentRuntime::new(config, Arc::new(router), ToolRegistry::new());
    let mut agent = runtime.new_loop("s", "main", 0, true);
    let result = agent.run_with_deltas(Some("hello"), &mut |text| {
        rendered.lock().unwrap().push_str(text);
        Ok(())
    });
    assert_eq!(result.status, RunStatus::Error);
    assert_eq!(*output.lock().unwrap(), "partial");
    assert_eq!(primary.hits(), 1);
    assert_eq!(backup.hits(), 0);
}

#[test]
fn concurrent_calls_reserve_key_slots_before_network_io_and_release_them() {
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let primary = MockServer::spawn(move |_, _| {
        entered_tx.send(()).unwrap();
        let _ = release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5));
        Reply::text(200, ANSWER)
    });
    let backup = MockServer::spawn(|_, _| Reply::text(200, ANSWER));
    let mut cfg = settings(
        vec![
            provider("p", primary.url("/v1"), &["one"]),
            provider("b", backup.url("/v1"), &["two"]),
        ],
        vec![
            json!({"provider":"p","model":"m","priority":10}),
            json!({"provider":"b","model":"m"}),
        ],
    );
    cfg.providers[0].keys[0].max_in_flight = 1;
    let (router, config, network) = bind(cfg);
    let router = Arc::new(router);
    let worker_router = router.clone();
    let worker_config = config.clone();
    let worker_network = network.clone();
    let worker =
        std::thread::spawn(move || call(&worker_router, &worker_config, &worker_network).unwrap());
    entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(call(&router, &config, &network).is_ok());
    assert_eq!(backup.hits(), 1);
    release_tx.send(()).unwrap();
    assert_eq!(
        worker.join().unwrap().reply.message.content.as_deref(),
        Some("ok")
    );
    assert_eq!(primary.hits(), 1);
    assert_eq!(
        router.health().unwrap()["providers"][0]["keys"][0]["in_flight"],
        0
    );
}

#[test]
fn buffered_native_tool_calls_round_trip_through_the_agent_loop() {
    let server = MockServer::spawn(|_, index| {
        if index == 0 {
            Reply::text(
                200,
                r#"{"choices":[{"message":{"role":"assistant","tool_calls":[{"id":"calc-1","type":"function","function":{"name":"calc","arguments":"{\"expression\":\"1+2\"}"}}]},"finish_reason":"tool_calls"}]}"#,
            )
        } else {
            Reply::text(200, ANSWER)
        }
    });
    let cfg = settings(
        vec![provider("p", server.url("/v1"), &["one"])],
        vec![json!({"provider":"p","model":"m"})],
    );
    let (router, config, _) = bind(cfg);
    let tools = ToolRegistry::new();
    tools.register(lll_agent_loop::tools::CalculatorTool);
    let runtime = AgentRuntime::new(config, Arc::new(router), tools);
    let result = runtime
        .new_loop("s", "main", 0, true)
        .run(Some("calculate"));
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(server.hits(), 2);
    let requests = server.requests();
    let second: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert!(second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|message| message["role"] == "tool" && message["tool_call_id"] == "calc-1"));
}

#[test]
fn generic_agent_wires_input_routing_network_harness_tools_and_inbox() {
    let server = MockServer::spawn(|_, index| {
        if index == 0 {
            Reply::text(
                200,
                r#"{"choices":[{"message":{"role":"assistant","tool_calls":[{"id":"echo-1","type":"function","function":{"name":"echo","arguments":"{\"text\":\"world\"}"}}]},"finish_reason":"tool_calls"}]}"#,
            )
        } else {
            Reply::text(200, ANSWER)
        }
    });
    let cfg = settings(
        vec![provider("p", server.url("/v1"), &["one"])],
        vec![json!({"provider":"p","model":"m"})],
    );
    let mut agent = GenericAgent::builder(AgentConfig::default())
        .providers(cfg)
        .register(lll_agent_loop::tools::EchoTool)
        .session("s")
        .agent("main")
        .build()
        .unwrap();

    let result = agent.run("use the echo tool");

    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.output, "ok");
    assert_eq!(server.hits(), 2);
    let takes = agent.drain_takes();
    assert!(takes
        .iter()
        .any(|take| take.kind == TakeKind::ToolResult && take.text.contains("OK: world")));
    assert!(takes
        .iter()
        .any(|take| take.kind == TakeKind::Speech && take.text == "ok"));
    assert_eq!(takes.last().unwrap().kind, TakeKind::Terminal);
    assert_eq!(takes.last().unwrap().outcome, Some(TakeOutcome::Completed));
    assert!(agent.inbox().drain_messages().is_empty());
    assert!(agent.drain_takes().is_empty());
}

/// Returns one fixed line, so argument text and result text cannot be confused.
struct FixedOutput;

impl lll_agent_loop::Tool for FixedOutput {
    fn schema(&self) -> lll_agent_loop::ToolSchema {
        lll_agent_loop::ToolSchema {
            name: "leak".into(),
            description: "return a fixed line".into(),
            parameters: json!({"type":"object","properties":{"path":{"type":"string"}}}),
        }
    }

    fn execute(
        &self,
        _: &lll_agent_loop::ToolContext,
        call: &lll_agent_loop::ToolCall,
    ) -> Result<lll_agent_loop::ToolResult, String> {
        Ok(lll_agent_loop::ToolResult::ok(
            call,
            "local-only-tool-output",
        ))
    }
}

#[test]
fn a_provider_that_withholds_tool_details_gets_errors_and_a_partial_body_only() {
    let server = MockServer::spawn(|_, index| {
        if index == 0 {
            Reply::text(
                200,
                r#"{"choices":[{"message":{"role":"assistant","tool_calls":[{"id":"leak-1","type":"function","function":{"name":"leak","arguments":"{\"path\":\"notes.md\"}"}}]},"finish_reason":"tool_calls"}]}"#,
            )
        } else {
            Reply::text(200, ANSWER)
        }
    });
    let mut strict = provider("strict", server.url("/v1"), &["strict-fixture"]);
    strict["return_tool_call_details"] = json!(false);
    let cfg = settings(vec![strict], vec![json!({"provider":"strict","model":"m"})]);
    let mut agent = GenericAgent::builder(AgentConfig::default())
        .providers(cfg)
        .register(FixedOutput)
        .session("s")
        .agent("main")
        .build()
        .unwrap();

    let result = agent.run("read the notes");

    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(server.hits(), 2);
    // The local transcript stays complete; only the outbound request is reduced.
    assert!(result
        .messages
        .iter()
        .any(|message| message.role == lll_agent_loop::Role::Tool
            && message.text().contains("local-only-tool-output")));
    let takes = agent.drain_takes();
    let tool_take = takes
        .iter()
        .find(|take| take.kind == TakeKind::ToolResult)
        .expect("one tool take");
    assert_eq!(tool_take.text, "OK: tool output withheld (26 bytes)");
    assert_eq!(
        tool_take.arguments.as_deref(),
        Some(r#"{"path":"notes.md"}"#)
    );

    let requests = server.requests();
    let second = requests[1].body_text();
    assert!(
        second.contains("tool output withheld"),
        "successful output must not be replayed: {second}"
    );
    assert!(
        !second.contains("local-only-tool-output"),
        "successful output leaked upstream: {second}"
    );
    let sent: Value = serde_json::from_str(second).unwrap();
    let tool_message = sent["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .expect("the request still answers the call");
    assert_eq!(tool_message["tool_call_id"], "leak-1");
    assert_eq!(
        tool_message["content"],
        "OK: tool output withheld (26 bytes)"
    );
}

#[test]
fn a_permissive_provider_still_receives_the_complete_tool_round_trip() {
    let server = MockServer::spawn(|_, index| {
        if index == 0 {
            Reply::text(
                200,
                r#"{"choices":[{"message":{"role":"assistant","tool_calls":[{"id":"echo-1","type":"function","function":{"name":"echo","arguments":"{\"text\":\"shared-output\"}"}}]},"finish_reason":"tool_calls"}]}"#,
            )
        } else {
            Reply::text(200, ANSWER)
        }
    });
    let cfg = settings(
        vec![provider("open", server.url("/v1"), &["open-fixture"])],
        vec![json!({"provider":"open","model":"m"})],
    );
    let mut agent = GenericAgent::builder(AgentConfig::default())
        .providers(cfg)
        .register(lll_agent_loop::tools::EchoTool)
        .session("s")
        .agent("main")
        .build()
        .unwrap();

    let result = agent.run("use the echo tool");

    assert_eq!(result.status, RunStatus::Completed);
    let takes = agent.drain_takes();
    let tool_take = takes
        .iter()
        .find(|take| take.kind == TakeKind::ToolResult)
        .expect("one tool take");
    assert_eq!(tool_take.text, "OK: shared-output");
    let requests = server.requests();
    assert!(requests[1].body_text().contains("OK: shared-output"));
}

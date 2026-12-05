//! Integration coverage for the host-controlled HTTP transport (`src/network`).
//!
//! Everything here runs against [`MockServer`], a bounded std-only HTTP/1.1 server on an
//! ephemeral loopback port: no real domain is ever resolved, every request is observable
//! on the wire, and each mock is joined on drop so a panicking test cannot leave an
//! accepting thread behind.
//!
//! The contract under test, in the order the tests follow it:
//!
//! * a module id must exist and its caller class (`tool`/`agent`) cannot be promoted;
//! * tools send once, agents retry, and a final HTTP error is a *response*, not an error;
//! * unsafe methods are only replayed with an explicit idempotency key;
//! * proxy routes are per module, are honoured, and never fall back to a direct socket;
//! * module routes ignore `HTTP_PROXY`-style environment variables (checked in a child
//!   process, so the suite never mutates its own environment);
//! * strict mode refuses untrusted plaintext HTTP before a socket is opened and reacts to
//!   a runtime toggle;
//! * every redirect hop is re-validated, and cross-origin hops lose their credentials;
//! * response bodies are size-bounded for both declared and chunked framing, and
//!   cancellation/deadline stops work before the send and during backoff.

#[path = "support/network_server.rs"]
mod network_server;

use lll_agent_loop::network::{
    Backoff, Method, ModuleConfig, ModuleKind, NetworkClient, NetworkConfig, NetworkErrorKind,
    NetworkRequest, ProxyRoute, RetryPolicy, StatusCode,
};
use lll_agent_loop::tool::CancellationToken;
use network_server::{closed_addr, MockServer, Reply};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

/// Test name of the subprocess-only case that proves env proxies are ignored.
const ENV_CHILD_TEST: &str = "env_isolation_child_uses_only_the_direct_route";

fn token() -> CancellationToken {
    CancellationToken::default()
}

fn request(method: Method, url: &str) -> NetworkRequest {
    NetworkRequest::new(method, url).expect("request URL must be accepted")
}

/// Deterministic retry timing: fixed backoff, no jitter, no server hints.
fn retry_policy(max_retries: usize, initial_millis: u64, max_millis: u64) -> RetryPolicy {
    RetryPolicy {
        max_retries,
        initial_interval_millis: initial_millis,
        max_interval_millis: max_millis,
        backoff: Backoff::Fixed,
        jitter: false,
        respect_retry_after: false,
        ..RetryPolicy::default()
    }
}

/// Config holding the default `model` agent module plus one extra module.
fn config_with(id: &str, module: ModuleConfig) -> NetworkConfig {
    let mut config = NetworkConfig::default();
    config.modules.insert(id.to_string(), module);
    config
}

fn proxied(url: &str) -> ModuleConfig {
    let mut module = ModuleConfig::tool();
    module.proxy = Some(ProxyRoute::Proxy {
        url: url.to_string(),
        username: None,
        password: None,
    });
    module
}

#[test]
fn defaults_describe_the_documented_contract() {
    let config = NetworkConfig::default();
    assert!(!config.strict_security, "strict mode defaults to off");
    assert!(config.trusted_http_hosts.is_empty());
    assert!(config.trusted_http_cidrs.is_empty());
    assert_eq!(
        config.modules.len(),
        1,
        "only the model module is predefined"
    );

    let model = config
        .modules
        .get("model")
        .expect("default config registers the model module");
    assert_eq!(model.kind, ModuleKind::Agent);
    assert_eq!(model.retry.max_retries, 3);
    assert_eq!(model.retry.retry_statuses, vec![429, 502, 503, 504]);
    assert!(model.proxy.is_none(), "modules inherit the default route");

    assert_eq!(ModuleConfig::tool().retry.max_retries, 0);
    assert_eq!(ModuleConfig::tool().kind, ModuleKind::Tool);
    assert_eq!(ModuleConfig::agent().kind, ModuleKind::Agent);

    config.validate().expect("the default config must validate");
    NetworkClient::new(config).expect("the default config must build a client");
}

#[test]
fn unknown_and_misclassified_modules_are_rejected() {
    let client = NetworkClient::new(config_with("search", ModuleConfig::tool()))
        .expect("config must build a client");

    let missing = client
        .module("missing")
        .err()
        .expect("an unregistered module id must be rejected");
    assert_eq!(missing.kind, NetworkErrorKind::UnknownModule);
    let missing_tool = client
        .tool_module("missing")
        .err()
        .expect("tool lookup of an unregistered module must be rejected");
    assert_eq!(missing_tool.kind, NetworkErrorKind::UnknownModule);

    // An agent module must not be usable as a tool and vice versa: the caller class is
    // host-declared and cannot be promoted by the caller.
    let wrong_kind = client
        .tool_module("model")
        .err()
        .expect("the agent module must not be exposed as a tool");
    assert_eq!(wrong_kind.kind, NetworkErrorKind::Forbidden);
    let wrong_kind = client
        .agent_module("search")
        .err()
        .expect("the tool module must not be exposed as an agent");
    assert_eq!(wrong_kind.kind, NetworkErrorKind::Forbidden);

    assert_eq!(
        client.tool_module("search").expect("tool module").kind(),
        ModuleKind::Tool
    );
    assert_eq!(
        client.agent_module("model").expect("agent module").kind(),
        ModuleKind::Agent
    );
}

#[test]
fn tool_module_sends_exactly_once_on_503() {
    // The policy is deliberately permissive: a tool module must still clamp to one send.
    let server = MockServer::spawn(|_, _| Reply::text(503, "busy"));
    let mut module = ModuleConfig::tool();
    module.retry = retry_policy(5, 5, 20);
    let client = NetworkClient::new(config_with("tool", module)).expect("config must build");
    let module = client.tool_module("tool").expect("tool module");

    let response = module
        .execute(request(Method::GET, &server.url("/busy")), &token())
        .expect("a final HTTP error is a response, not a transport error");

    assert_eq!(response.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.attempts, 1);
    assert_eq!(response.text().expect("utf-8 body"), "busy");
    assert_eq!(
        server.wait_for_hits(1, Duration::from_secs(2)),
        1,
        "the tool request must reach the server"
    );
    assert_eq!(
        server.quiet(Duration::from_millis(200)),
        1,
        "a tool module must never be re-sent"
    );
}

#[test]
fn agent_module_retries_503_until_success() {
    let server = MockServer::spawn(|_, index| {
        if index < 2 {
            Reply::text(503, "warming up")
        } else {
            Reply::text(200, "ready")
        }
    });
    let mut module = ModuleConfig::agent();
    module.retry = retry_policy(2, 5, 20);
    let client = NetworkClient::new(config_with("agent", module)).expect("config must build");
    let module = client.agent_module("agent").expect("agent module");

    let response = module
        .execute(request(Method::GET, &server.url("/health")), &token())
        .expect("the retried request must succeed");

    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.text().expect("utf-8 body"), "ready");
    assert_eq!(response.attempts, 3, "initial attempt plus two retries");
    assert_eq!(response.redirects, 0);
    assert_eq!(server.wait_for_hits(3, Duration::from_secs(5)), 3);
    assert_eq!(server.quiet(Duration::from_millis(200)), 3);
}

#[test]
fn agent_module_returns_the_last_response_when_retries_exhaust() {
    let server = MockServer::spawn(|_, _| Reply::text(503, "still busy"));
    let mut module = ModuleConfig::agent();
    module.retry = retry_policy(2, 5, 20);
    let client = NetworkClient::new(config_with("agent", module)).expect("config must build");
    let module = client.agent_module("agent").expect("agent module");

    let response = module
        .execute(request(Method::GET, &server.url("/busy")), &token())
        .expect("exhausted retries still return the last response");

    assert_eq!(response.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.attempts, 3);
    assert_eq!(response.text().expect("utf-8 body"), "still busy");
    assert_eq!(server.wait_for_hits(3, Duration::from_secs(5)), 3);
    assert_eq!(
        server.quiet(Duration::from_millis(200)),
        3,
        "retries are bounded by max_retries"
    );
}

#[test]
fn post_without_idempotency_key_is_never_replayed() {
    let server = MockServer::spawn(|_, _| Reply::text(503, "busy"));
    let mut module = ModuleConfig::agent();
    module.retry = retry_policy(3, 5, 20);
    let client = NetworkClient::new(config_with("agent", module)).expect("config must build");
    let module = client.agent_module("agent").expect("agent module");

    let post = request(Method::POST, &server.url("/apply"))
        .json(&["apply", "once"])
        .expect("json body");
    let response = module
        .execute(post, &token())
        .expect("a rejected POST is still a response");

    assert_eq!(response.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response.attempts, 1,
        "an unsafe method without opt-in is not replayed"
    );
    assert_eq!(server.wait_for_hits(1, Duration::from_secs(2)), 1);
    assert_eq!(server.quiet(Duration::from_millis(200)), 1);
}

#[test]
fn post_with_idempotency_key_repeats_the_same_body() {
    let server = MockServer::spawn(|_, _| Reply::text(503, "busy"));
    let mut module = ModuleConfig::agent();
    module.retry = retry_policy(2, 5, 20);
    let client = NetworkClient::new(config_with("agent", module)).expect("config must build");
    let module = client.agent_module("agent").expect("agent module");

    let post = request(Method::POST, &server.url("/apply"))
        .json(&["apply", "twice"])
        .expect("json body")
        .with_idempotency_key("stable-key-1")
        .expect("idempotency key");
    let response = module
        .execute(post, &token())
        .expect("a rejected POST is still a response");

    assert_eq!(response.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.attempts, 3);
    assert_eq!(server.wait_for_hits(3, Duration::from_secs(5)), 3);

    let seen = server.requests();
    assert_eq!(seen.len(), 3);
    for recorded in &seen {
        assert_eq!(recorded.method, "POST");
        assert_eq!(recorded.origin_target(), "/apply");
        assert_eq!(recorded.body_text(), r#"["apply","twice"]"#);
        assert_eq!(recorded.header("idempotency-key"), Some("stable-key-1"));
        assert_eq!(recorded.header("content-type"), Some("application/json"));
    }
}

#[test]
fn each_module_reaches_only_its_own_proxy() {
    let first = MockServer::spawn(|_, _| Reply::text(200, "first-proxy"));
    let second = MockServer::spawn(|_, _| Reply::text(200, "second-proxy"));

    let mut config = NetworkConfig::default();
    config
        .modules
        .insert("alpha".to_string(), proxied(&first.base_url()));
    config
        .modules
        .insert("beta".to_string(), proxied(&second.base_url()));
    let client = NetworkClient::new(config).expect("config must build");

    let alpha = client.tool_module("alpha").expect("alpha module");
    let beta = client.tool_module("beta").expect("beta module");

    // `.invalid` never resolves: correct routing means the proxy answers, not DNS.
    let response = alpha
        .execute(
            request(Method::GET, "http://origin.invalid/alpha"),
            &token(),
        )
        .expect("proxied request must be answered by the proxy");
    assert_eq!(response.text().expect("utf-8 body"), "first-proxy");

    let response = beta
        .execute(request(Method::GET, "http://origin.invalid/beta"), &token())
        .expect("proxied request must be answered by the proxy");
    assert_eq!(response.text().expect("utf-8 body"), "second-proxy");

    assert_eq!(first.hits(), 1, "alpha must reach only its own proxy");
    assert_eq!(second.hits(), 1, "beta must reach only its own proxy");

    let alpha_seen = first.requests();
    assert_eq!(alpha_seen.len(), 1);
    assert!(
        alpha_seen[0].is_absolute_form(),
        "a proxy receives absolute-form targets"
    );
    assert_eq!(alpha_seen[0].target, "http://origin.invalid/alpha");
    assert_eq!(alpha_seen[0].origin_target(), "/alpha");

    let beta_seen = second.requests();
    assert_eq!(beta_seen.len(), 1);
    assert_eq!(beta_seen[0].target, "http://origin.invalid/beta");
}

#[test]
fn dead_proxy_never_falls_back_to_a_direct_connection() {
    let direct = MockServer::spawn(|_, _| Reply::text(200, "direct"));
    let dead = closed_addr();
    let module = proxied(&format!("http://{dead}"));
    let client = NetworkClient::new(config_with("proxied", module)).expect("config must build");
    let module = client.tool_module("proxied").expect("proxied module");

    let error = module
        .execute(request(Method::GET, &direct.url("/fallback")), &token())
        .err()
        .expect("a dead proxy must fail the request instead of connecting directly");

    assert!(
        matches!(
            error.kind,
            NetworkErrorKind::Connect
                | NetworkErrorKind::Connection
                | NetworkErrorKind::Proxy
                | NetworkErrorKind::ProxyRejected
        ),
        "unexpected failure class: {:?}",
        error.kind
    );
    assert_eq!(error.attempts, 1, "a tool module does not retry");
    assert_eq!(
        direct.quiet(Duration::from_millis(250)),
        0,
        "a failed proxy must never degrade to a direct connection"
    );
}

#[test]
fn direct_module_ignores_proxy_environment_variables() {
    // The parent only records; it must stay untouched. Environment variables are set on
    // the child command line, never in this process, so parallel tests are unaffected.
    let recorder = MockServer::spawn(|_, _| Reply::text(200, "proxy-must-not-see-this"));
    let proxy_url = recorder.base_url();
    let exe = std::env::current_exe().expect("current test executable");

    let output = Command::new(&exe)
        .args([
            "--exact",
            ENV_CHILD_TEST,
            "--ignored",
            "--test-threads=1",
            "--nocapture",
        ])
        .env("HTTP_PROXY", &proxy_url)
        .env("http_proxy", &proxy_url)
        .env("HTTPS_PROXY", &proxy_url)
        .env("https_proxy", &proxy_url)
        .env("ALL_PROXY", &proxy_url)
        .env("all_proxy", &proxy_url)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .expect("spawning the isolation child must work");

    assert!(
        output.status.success(),
        "child test failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // Guard against a false green: libtest exits 0 when the filter matches nothing, so an
    // accidental rename of the child test would silently turn this case into a no-op.
    let child_stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        child_stdout.contains("1 passed"),
        "the child process must actually run the ignored case; output was:\n{child_stdout}"
    );
    assert_eq!(
        recorder.quiet(Duration::from_millis(250)),
        0,
        "a direct module must ignore HTTP_PROXY/ALL_PROXY from the environment"
    );
}

/// Child process body for [`direct_module_ignores_proxy_environment_variables`].
///
/// It inherits a poisoned environment and must still reach its own loopback server: a
/// request that honoured `HTTP_PROXY` would go to the parent's recorder instead, so both
/// the body and the hit count would disagree. `#[ignore]` keeps it out of normal runs.
#[test]
#[ignore = "spawned as a child process with proxy environment variables set"]
fn env_isolation_child_uses_only_the_direct_route() {
    let server = MockServer::spawn(|_, _| Reply::text(200, "child-direct"));
    let client = NetworkClient::new(NetworkConfig::default()).expect("config must build");
    let module = client.agent_module("model").expect("model module");

    let response = module
        .execute(request(Method::GET, &server.url("/probe")), &token())
        .expect("the direct route must succeed even with proxy variables set");

    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.text().expect("utf-8 body"), "child-direct");
    assert_eq!(server.wait_for_hits(1, Duration::from_secs(2)), 1);
    assert!(
        !server.requests()[0].is_absolute_form(),
        "no proxy was used"
    );
}

#[test]
fn strict_mode_blocks_untrusted_plaintext_without_connecting() {
    let server = MockServer::spawn(|_, _| Reply::text(200, "untrusted"));
    let config = NetworkConfig { strict_security: true, ..NetworkConfig::default() };
    let client = NetworkClient::new(config).expect("config must build");
    let module = client.agent_module("model").expect("model module");

    let error = module
        .execute(request(Method::GET, &server.url("/blocked")), &token())
        .err()
        .expect("strict mode must reject untrusted plaintext HTTP");
    assert_eq!(error.kind, NetworkErrorKind::Forbidden);
    assert_eq!(
        server.quiet(Duration::from_millis(250)),
        0,
        "the destination was refused before any socket was opened"
    );
}

#[test]
fn security_toggle_flips_an_existing_module_client() {
    let server = MockServer::spawn(|_, _| Reply::text(200, "reachable"));
    let config = NetworkConfig { strict_security: true, ..NetworkConfig::default() };
    let client = NetworkClient::new(config).expect("config must build");
    let module = client.agent_module("model").expect("model module");
    let security = client.security_mode();
    let url = server.url("/toggle");

    let error = module
        .execute(request(Method::GET, &url), &token())
        .err()
        .expect("strict mode is on at construction time");
    assert_eq!(error.kind, NetworkErrorKind::Forbidden);

    // The toggle is observed before the next send, without rebuilding the client.
    security.set_enabled(false);
    let response = module
        .execute(request(Method::GET, &url), &token())
        .expect("disabling strict mode must allow the plaintext request");
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(server.wait_for_hits(1, Duration::from_secs(2)), 1);

    security.set_enabled(true);
    let error = module
        .execute(request(Method::GET, &url), &token())
        .err()
        .expect("re-enabling strict mode must block again");
    assert_eq!(error.kind, NetworkErrorKind::Forbidden);
    assert_eq!(
        server.quiet(Duration::from_millis(250)),
        1,
        "a refused request must not add a connection"
    );
}

#[test]
fn trusted_host_and_cidr_authorize_literal_destinations_only() {
    let server = MockServer::spawn(|_, _| Reply::text(200, "trusted"));

    let mut by_host = NetworkConfig { strict_security: true, ..NetworkConfig::default() };
    by_host.trusted_http_hosts.push("127.0.0.1".to_string());
    let client = NetworkClient::new(by_host).expect("config must build");
    let module = client.agent_module("model").expect("model module");
    let response = module
        .execute(request(Method::GET, &server.url("/trusted")), &token())
        .expect("an exactly trusted host is allowed over plaintext");
    assert_eq!(response.status, StatusCode::OK);

    let mut by_cidr = NetworkConfig { strict_security: true, ..NetworkConfig::default() };
    by_cidr
        .trusted_http_cidrs
        .push("127.0.0.0/8".parse().expect("loopback CIDR"));
    let client = NetworkClient::new(by_cidr).expect("config must build");
    let module = client.agent_module("model").expect("model module");
    let response = module
        .execute(request(Method::GET, &server.url("/cidr")), &token())
        .expect("a literal IP inside a trusted CIDR is allowed");
    assert_eq!(response.status, StatusCode::OK);

    // A hostname is not a CIDR member, and the policy must not resolve it to fake one.
    let error = module
        .execute(
            request(Method::GET, "http://localhost.invalid/not-trusted"),
            &token(),
        )
        .err()
        .expect("an untrusted hostname must be refused even when its CIDR would match");
    assert_eq!(error.kind, NetworkErrorKind::Forbidden);
}

#[test]
fn redirect_hops_are_revalidated_and_strip_cross_origin_credentials() {
    let target = MockServer::spawn(|_, _| Reply::text(200, "arrived"));
    let location = target.url("/next");
    let redirector = MockServer::spawn(move |_, _| Reply::redirect(302, &location));

    let client = NetworkClient::new(NetworkConfig::default()).expect("config must build");
    let module = client.agent_module("model").expect("model module");
    let start = request(Method::GET, &redirector.url("/start"))
        .header("authorization", "Bearer secret")
        .expect("authorization header")
        .header("x-custom-secret", "private")
        .expect("custom header")
        .header("accept", "application/json")
        .expect("accept header");

    let response = module
        .execute(start, &token())
        .expect("a same-scheme redirect must be followed");
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.redirects, 1);
    assert_eq!(response.attempts, 1, "redirects are not retries");
    assert_eq!(response.text().expect("utf-8 body"), "arrived");

    let origin = redirector.requests();
    assert_eq!(origin.len(), 1);
    assert_eq!(origin[0].origin_target(), "/start");
    assert_eq!(origin[0].header("authorization"), Some("Bearer secret"));
    assert_eq!(origin[0].header("x-custom-secret"), Some("private"));

    let hop = target.requests();
    assert_eq!(hop.len(), 1);
    assert_eq!(hop[0].origin_target(), "/next");
    assert!(!hop[0].is_absolute_form());
    assert_eq!(
        hop[0].header("authorization"),
        None,
        "cross-origin hops must not carry credentials"
    );
    assert_eq!(hop[0].header("x-custom-secret"), None);
    assert_eq!(hop[0].header("idempotency-key"), None);
    assert_eq!(
        hop[0].header("accept"),
        Some("application/json"),
        "non-sensitive negotiation headers survive"
    );
}

#[test]
fn redirect_to_untrusted_destination_is_refused_before_connecting() {
    // `.invalid` must never be dialled: the hop is rejected by policy, not by DNS.
    let redirector =
        MockServer::spawn(|_, _| Reply::redirect(302, "http://untrusted.invalid/next"));
    let mut config = NetworkConfig { strict_security: true, ..NetworkConfig::default() };
    config.trusted_http_hosts.push("127.0.0.1".to_string());
    let client = NetworkClient::new(config).expect("config must build");
    let module = client.agent_module("model").expect("model module");

    let error = module
        .execute(request(Method::GET, &redirector.url("/start")), &token())
        .err()
        .expect("a redirect hop is validated like a fresh request");
    assert_eq!(error.kind, NetworkErrorKind::Forbidden);
    assert_eq!(redirector.wait_for_hits(1, Duration::from_secs(2)), 1);
    assert_eq!(redirector.quiet(Duration::from_millis(200)), 1);
}

#[test]
fn redirect_limits_and_bodies_are_enforced_per_hop() {
    // max_redirects = 0 disables following entirely.
    let target = MockServer::spawn(|_, _| Reply::text(200, "never"));
    let location = target.url("/next");
    let redirector = MockServer::spawn(move |_, _| Reply::redirect(302, &location));
    let mut config = NetworkConfig::default();
    config.limits.max_redirects = 0;
    let client = NetworkClient::new(config).expect("config must build");
    let module = client.agent_module("model").expect("model module");

    let error = module
        .execute(request(Method::GET, &redirector.url("/start")), &token())
        .err()
        .expect("a disabled redirect must not be followed");
    assert_eq!(error.kind, NetworkErrorKind::Redirect);
    assert_eq!(target.quiet(Duration::from_millis(200)), 0);

    // A cross-origin redirect must not forward an unsafe method's body.
    let body_target = MockServer::spawn(|_, _| Reply::text(200, "forwarded"));
    let location = body_target.url("/next");
    let body_redirector = MockServer::spawn(move |_, _| Reply::redirect(307, &location));
    let client = NetworkClient::new(NetworkConfig::default()).expect("config must build");
    let module = client.agent_module("model").expect("model module");

    let post = request(Method::POST, &body_redirector.url("/apply"))
        .json(&["apply"])
        .expect("json body")
        .with_idempotency_key("key-for-redirect")
        .expect("idempotency key");
    let error = module
        .execute(post, &token())
        .err()
        .expect("a cross-origin redirect must not replay a body");
    assert_eq!(error.kind, NetworkErrorKind::Forbidden);
    assert_eq!(
        body_target.quiet(Duration::from_millis(200)),
        0,
        "the cross-origin hop must not be reached at all"
    );

    // Same-origin replay stays opt-in; without a key the unsafe request is not repeated.
    let plain_target = MockServer::spawn(|_, _| Reply::text(200, "should-not-matter"));
    let location = plain_target.url("/next");
    let plain_redirector = MockServer::spawn(move |_, _| Reply::redirect(307, &location));
    let post = request(Method::POST, &plain_redirector.url("/apply"))
        .json(&["apply"])
        .expect("json body");
    let error = module
        .execute(post, &token())
        .err()
        .expect("a 307 must not replay an unsafe request without a key");
    assert_eq!(error.kind, NetworkErrorKind::Redirect);
    assert_eq!(plain_target.quiet(Duration::from_millis(200)), 0);

    // With a key, a same-origin 307 replays the identical body and key.
    let replay = MockServer::spawn(|_, index| {
        if index == 0 {
            Reply::redirect(307, "/apply-again")
        } else {
            Reply::text(200, "replayed")
        }
    });
    let post = request(Method::POST, &replay.url("/apply"))
        .json(&["apply", "again"])
        .expect("json body")
        .with_idempotency_key("replay-key")
        .expect("idempotency key");
    let response = module
        .execute(post, &token())
        .expect("a same-origin replay with a key must be followed");
    assert_eq!(response.text().expect("utf-8 body"), "replayed");
    assert_eq!(response.redirects, 1);
    let seen = replay.requests();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1].body_text(), r#"["apply","again"]"#);
    assert_eq!(seen[1].header("idempotency-key"), Some("replay-key"));
    assert_eq!(seen[1].origin_target(), "/apply-again");
}

#[test]
fn response_body_limit_applies_to_declared_and_chunked_lengths() {
    // Declared length above the ceiling is refused before the body is buffered.
    let declared = MockServer::spawn(|_, _| {
        Reply::with_headers(200, &[("content-length", "4096")], &[b'x'; 4096])
    });
    let mut config = NetworkConfig::default();
    config.limits.max_response_bytes = 64;
    let client = NetworkClient::new(config).expect("config must build");
    let module = client.agent_module("model").expect("model module");

    let error = module
        .execute(request(Method::GET, &declared.url("/huge")), &token())
        .err()
        .expect("a declared length above the limit must be rejected");
    assert_eq!(error.kind, NetworkErrorKind::ResponseTooLarge);
    assert_eq!(declared.wait_for_hits(1, Duration::from_secs(2)), 1);

    // Chunked framing hides the length, so the ceiling must be enforced while reading.
    let chunked = MockServer::spawn(|_, _| {
        let payload = [b'z'; 200];
        Reply::chunked(200, &[&payload[0..100], &payload[100..200]])
    });
    let mut config = NetworkConfig::default();
    config.limits.max_response_bytes = 64;
    let client = NetworkClient::new(config).expect("config must build");
    let module = client.agent_module("model").expect("model module");

    let error = module
        .execute(request(Method::GET, &chunked.url("/chunked")), &token())
        .err()
        .expect("a chunked body above the limit must be rejected");
    assert_eq!(error.kind, NetworkErrorKind::ResponseTooLarge);

    // A chunked body inside the limit is buffered completely.
    let small = MockServer::spawn(|_, _| Reply::chunked(200, &[&b"hello"[..], &b" world"[..]]));
    let mut config = NetworkConfig::default();
    config.limits.max_response_bytes = 1024;
    let client = NetworkClient::new(config).expect("config must build");
    let module = client.agent_module("model").expect("model module");

    let response = module
        .execute(request(Method::GET, &small.url("/chunked")), &token())
        .expect("a chunked body inside the limit must be accepted");
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.text().expect("utf-8 body"), "hello world");
}

#[test]
fn cancelled_and_expired_deadlines_stop_before_sending() {
    let server = MockServer::spawn(|_, _| Reply::text(200, "unexpected"));
    let client = NetworkClient::new(NetworkConfig::default()).expect("config must build");
    let module = client.agent_module("model").expect("model module");

    let cancelled = CancellationToken::default();
    cancelled.cancel();
    let error = module
        .execute(request(Method::GET, &server.url("/cancelled")), &cancelled)
        .err()
        .expect("a cancelled token must stop the request");
    assert_eq!(error.kind, NetworkErrorKind::Cancelled);
    assert_eq!(
        error.attempts, 0,
        "nothing was sent, so nothing was attempted"
    );

    let expired = CancellationToken::default().with_timeout(Duration::ZERO);
    let error = module
        .execute(request(Method::GET, &server.url("/expired")), &expired)
        .err()
        .expect("an exhausted deadline must stop the request");
    assert_eq!(error.kind, NetworkErrorKind::DeadlineExceeded);

    assert_eq!(
        server.quiet(Duration::from_millis(250)),
        0,
        "neither a cancelled nor an expired request may reach the server"
    );
}

#[test]
fn cancellation_interrupts_retry_backoff() {
    let server = MockServer::spawn(|_, _| Reply::text(503, "busy"));
    let mut module = ModuleConfig::agent();
    // A backoff far longer than the test: only cancellation can end it early.
    module.retry = retry_policy(3, 5_000, 5_000);
    let client = NetworkClient::new(config_with("agent", module)).expect("config must build");
    let module = client.agent_module("agent").expect("agent module");

    let cancellation = CancellationToken::default();
    let canceller = {
        let cancellation = cancellation.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            cancellation.cancel();
        })
    };

    let started = Instant::now();
    let error = module
        .execute(request(Method::GET, &server.url("/busy")), &cancellation)
        .err()
        .expect("cancellation during backoff must stop the retry loop");
    let elapsed = started.elapsed();
    canceller.join().expect("canceller thread must join");

    assert_eq!(error.kind, NetworkErrorKind::Cancelled);
    assert_eq!(error.attempts, 1, "the retry never started");
    assert!(
        elapsed < Duration::from_secs(3),
        "cancellation waited for the full backoff instead of interrupting it: {elapsed:?}"
    );
    assert_eq!(server.wait_for_hits(1, Duration::from_secs(2)), 1);
    assert_eq!(
        server.quiet(Duration::from_millis(200)),
        1,
        "a cancelled backoff must not send another attempt"
    );
}

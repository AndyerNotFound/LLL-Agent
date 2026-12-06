//! Integration coverage for the unified TLS networking path.
//!
//! Every test drives a loopback TLS server started by this binary, so nothing here
//! needs an external network, a DNS answer, or a fixture certificate. What the tests
//! pin down:
//!
//! * HTTPS under strict security succeeds when the peer chains to an explicitly
//!   imported PEM or DER anchor, for both IP and DNS subject names;
//! * importing an anchor never widens trust: hostname and validity checks still
//!   apply, and an unimported self-signed certificate is refused;
//! * anchors belong only to the module that declares them;
//! * certificate failures surface as `NetworkErrorKind::Certificate` after exactly
//!   one attempt, and unusable anchor material is refused before any socket exists.
//!
//! No test disables verification, and the server never prints private key material.

#[path = "support/tls_server.rs"]
mod tls_server;

use std::collections::BTreeMap;
use std::time::Duration;

use lll_agent_loop::network::{
    Method, ModuleClient, ModuleConfig, NetworkClient, NetworkConfig, NetworkError,
    NetworkErrorKind, NetworkRequest, NetworkResponse, RetryPolicy, TrustAnchor,
};
use lll_agent_loop::tool::CancellationToken;

use tls_server::{Connection, ServerIdentity, TestCert, TestTlsServer, ValidFor, BODY};

/// Bound for one HTTPS round trip and for waiting on one recorded server outcome.
const TEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Address the loopback server always listens on.
const ADDRESS: &str = "127.0.0.1";

/// Name only the generated certificate can satisfy; `.invalid` never resolves, so a
/// certificate naming it can only ever fail the hostname check.
const WRONG_HOSTNAME: &str = "not-the-server.invalid";

/// Agent-class configuration with exactly one `model` module carrying `anchors`.
///
/// Strict security stays on, which is the mode under test: HTTPS is allowed, plain
/// text is not, and nothing here needs a trusted plaintext host.
fn agent_config(anchors: Vec<TrustAnchor>) -> NetworkConfig {
    let mut modules = BTreeMap::new();
    modules.insert(
        String::from("model"),
        ModuleConfig {
            additional_root_certificates: anchors,
            ..ModuleConfig::agent()
        },
    );
    NetworkConfig {
        strict_security: true,
        modules,
        ..NetworkConfig::default()
    }
}

fn network_client(anchors: Vec<TrustAnchor>) -> NetworkClient {
    let config = agent_config(anchors);
    NetworkClient::new(config).expect("network client with imported anchors")
}

/// The `model` module of a client built with `anchors`.
fn agent_client(anchors: Vec<TrustAnchor>) -> ModuleClient {
    let client = network_client(anchors);
    client.agent_module("model").expect("agent module")
}

fn pem_anchor(cert: &TestCert) -> TrustAnchor {
    TrustAnchor::Pem(cert.pem())
}

fn der_anchor(cert: &TestCert) -> TrustAnchor {
    TrustAnchor::Der(cert.der())
}

fn get(module: &ModuleClient, url: &str) -> Result<NetworkResponse, NetworkError> {
    let request = NetworkRequest::new(Method::GET, url).expect("request URL");
    module.execute(request, &CancellationToken::default())
}

/// Same as [`get`], but a failure reports what the loopback server actually saw.
fn expect_served(server: &TestTlsServer, module: &ModuleClient, url: &str) -> NetworkResponse {
    match get(module, url) {
        Ok(response) => response,
        Err(error) => panic!(
            "verified HTTPS response failed: {error}; accepted={}; outcomes={:?}",
            server.accepted(),
            server.outcomes()
        ),
    }
}

fn assert_served(response: &NetworkResponse) {
    assert_eq!(response.status.as_u16(), 200);
    assert_eq!(response.text().expect("UTF-8 body"), BODY);
    assert_eq!(response.attempts, 1, "one attempt for a served request");
}

/// Assert a TLS rejection that was reached exactly once.
///
/// The attempt count is the important half: a certificate failure must never be
/// retried, and must never be turned into a plaintext fallback.
fn assert_certificate_rejection(error: &NetworkError) {
    assert_eq!(
        error.kind,
        NetworkErrorKind::Certificate,
        "unexpected error kind for a certificate failure: {error}"
    );
    assert_eq!(
        error.attempts, 1,
        "certificate failures must not be retried"
    );
}

#[test]
fn imported_pem_anchor_verifies_self_signed_ip_certificate() {
    let cert = TestCert::self_signed(&[ADDRESS], ValidFor::Current);
    let server = TestTlsServer::start(ServerIdentity::single(&cert));
    let module = agent_client(vec![pem_anchor(&cert)]);

    let url = server.url(ADDRESS);
    let response = expect_served(&server, &module, &url);

    assert_served(&response);
    assert_eq!(server.accepted(), 1, "one socket for one request");
    assert_eq!(server.wait_for(1, TEST_TIMEOUT), vec![Connection::Served]);
}

#[test]
fn imported_der_anchor_verifies_self_signed_ip_certificate() {
    let cert = TestCert::self_signed(&[ADDRESS], ValidFor::Current);
    let server = TestTlsServer::start(ServerIdentity::single(&cert));
    let module = agent_client(vec![der_anchor(&cert)]);

    let url = server.url(ADDRESS);
    let response = expect_served(&server, &module, &url);

    assert_served(&response);
    assert_eq!(server.accepted(), 1, "one socket for one request");
    assert_eq!(server.wait_for(1, TEST_TIMEOUT), vec![Connection::Served]);
}

#[test]
fn imported_pem_anchor_verifies_dns_san_for_localhost() {
    let cert = TestCert::self_signed(&["localhost"], ValidFor::Current);
    let server = TestTlsServer::start(ServerIdentity::single(&cert));
    let module = agent_client(vec![pem_anchor(&cert)]);

    // The certificate names a DNS host, so the request has to use that host rather
    // than the IP literal the server happens to listen on.
    let url = server.url("localhost");
    let response = expect_served(&server, &module, &url);

    assert_served(&response);
    assert_eq!(server.accepted(), 1, "one socket for one request");
    assert_eq!(server.wait_for(1, TEST_TIMEOUT), vec![Connection::Served]);
}

#[test]
fn untrusted_self_signed_certificate_is_rejected_without_retry() {
    let cert = TestCert::self_signed(&[ADDRESS], ValidFor::Current);
    let server = TestTlsServer::start(ServerIdentity::single(&cert));
    let mut modules = BTreeMap::new();
    modules.insert(
        String::from("model"),
        ModuleConfig {
            // Deliberately permissive: other transport errors would be retried, so a
            // second attempt here would prove certificate failures are retryable.
            retry: RetryPolicy {
                max_retries: 5,
                ..RetryPolicy::default()
            },
            ..ModuleConfig::agent()
        },
    );
    // No imported anchor at all: this is the "self-signed but not trusted" case.
    let config = NetworkConfig {
        strict_security: true,
        modules,
        ..NetworkConfig::default()
    };
    let client = NetworkClient::new(config).expect("network client");
    let module = client.agent_module("model").expect("agent module");

    let url = server.url(ADDRESS);
    let error = get(&module, &url).expect_err("untrusted certificate");

    assert_certificate_rejection(&error);
    assert_eq!(
        server.accepted(),
        1,
        "a certificate failure must not be retried"
    );
    assert_eq!(server.wait_for(1, TEST_TIMEOUT), vec![Connection::Rejected]);
}

#[test]
fn imported_anchor_still_enforces_hostname_verification() {
    // The same certificate is trusted *and* presented, so only the hostname check can
    // reject this connection.
    let cert = TestCert::self_signed(&[WRONG_HOSTNAME], ValidFor::Current);
    let server = TestTlsServer::start(ServerIdentity::single(&cert));
    let module = agent_client(vec![pem_anchor(&cert)]);

    let url = server.url(ADDRESS);
    let error = get(&module, &url).expect_err("hostname mismatch");

    assert_certificate_rejection(&error);
    assert_eq!(server.accepted(), 1);
    assert_eq!(server.wait_for(1, TEST_TIMEOUT), vec![Connection::Rejected]);
}

#[test]
fn expired_imported_certificate_is_rejected() {
    let cert = TestCert::self_signed(&[ADDRESS], ValidFor::Expired);
    let server = TestTlsServer::start(ServerIdentity::single(&cert));
    let module = agent_client(vec![pem_anchor(&cert)]);

    let url = server.url(ADDRESS);
    let error = get(&module, &url).expect_err("expired certificate");

    assert_certificate_rejection(&error);
    assert_eq!(server.accepted(), 1);
    assert_eq!(server.wait_for(1, TEST_TIMEOUT), vec![Connection::Rejected]);
}

#[test]
fn not_yet_valid_imported_certificate_is_rejected() {
    let cert = TestCert::self_signed(&[ADDRESS], ValidFor::NotYetValid);
    let server = TestTlsServer::start(ServerIdentity::single(&cert));
    let module = agent_client(vec![pem_anchor(&cert)]);

    let url = server.url(ADDRESS);
    let error = get(&module, &url).expect_err("certificate from the future");

    assert_certificate_rejection(&error);
    assert_eq!(server.accepted(), 1);
    assert_eq!(server.wait_for(1, TEST_TIMEOUT), vec![Connection::Rejected]);
}

#[test]
fn leaf_signed_by_imported_authority_is_accepted_with_root_in_chain() {
    // A real chain this time: the leaf is not its own issuer, so verification has to
    // build a path to the imported authority. The authority is also sent as the second
    // certificate, which deployments commonly do.
    let authority = TestCert::authority();
    let leaf = TestCert::leaf(&authority, &[ADDRESS]);
    let server = TestTlsServer::start(ServerIdentity::with_issuer(&leaf, &authority));
    let module = agent_client(vec![pem_anchor(&authority)]);

    let url = server.url(ADDRESS);
    let response = expect_served(&server, &module, &url);

    assert_served(&response);
    assert_eq!(server.accepted(), 1);
    assert_eq!(server.wait_for(1, TEST_TIMEOUT), vec![Connection::Served]);
}

#[test]
fn pem_anchor_bundle_may_carry_several_certificates() {
    // One `TrustAnchor::Pem` entry holding authority plus leaf: the transport is
    // expected to import every certificate in the bundle, not only the first one.
    let authority = TestCert::authority();
    let leaf = TestCert::leaf(&authority, &[ADDRESS]);
    let server = TestTlsServer::start(ServerIdentity::single(&leaf));
    let bundle = format!("{}{}", authority.pem(), leaf.pem());
    let module = agent_client(vec![TrustAnchor::Pem(bundle)]);

    let url = server.url(ADDRESS);
    let response = expect_served(&server, &module, &url);

    assert_served(&response);
    assert_eq!(server.accepted(), 1);
    assert_eq!(server.wait_for(1, TEST_TIMEOUT), vec![Connection::Served]);
}

#[test]
fn trust_anchors_are_scoped_to_the_module_that_declares_them() {
    let cert = TestCert::self_signed(&[ADDRESS], ValidFor::Current);
    let server = TestTlsServer::start(ServerIdentity::single(&cert));
    let mut modules = BTreeMap::new();
    modules.insert(
        String::from("model"),
        ModuleConfig {
            additional_root_certificates: vec![pem_anchor(&cert)],
            ..ModuleConfig::agent()
        },
    );
    // Neither of these declares the anchor: one is a tool, one is another agent.
    modules.insert(String::from("audit"), ModuleConfig::tool());
    modules.insert(String::from("planner"), ModuleConfig::agent());
    let config = NetworkConfig {
        strict_security: true,
        modules,
        ..NetworkConfig::default()
    };
    let client = NetworkClient::new(config).expect("network client");
    let url = server.url(ADDRESS);

    let tool = client.tool_module("audit").expect("tool module");
    let error = get(&tool, &url).expect_err("tool module trusts nothing");
    assert_certificate_rejection(&error);

    let sibling = client.agent_module("planner").expect("agent module");
    let error = get(&sibling, &url).expect_err("sibling module trusts nothing");
    assert_certificate_rejection(&error);

    // The module that did declare the anchor still works afterwards: a denial in one
    // module must not leak into another.
    let model = client.agent_module("model").expect("model module");
    assert_served(&expect_served(&server, &model, &url));

    assert_eq!(server.accepted(), 3, "one socket per request, none retried");
    let observed = server.wait_for(3, TEST_TIMEOUT);
    let expected = vec![
        Connection::Rejected,
        Connection::Rejected,
        Connection::Served,
    ];
    assert_eq!(observed, expected);
}

#[test]
fn invalid_anchor_material_fails_before_any_connection() {
    let cert = TestCert::self_signed(&[ADDRESS], ValidFor::Current);
    let server = TestTlsServer::start(ServerIdentity::single(&cert));

    // A truncated DER SEQUENCE and a PEM whose payload is not a certificate. Both
    // must be refused while the client is built, before a socket exists.
    let invalid = [
        TrustAnchor::Der(vec![0x30, 0x00]),
        TrustAnchor::Pem(String::from(
            "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n",
        )),
    ];
    for anchor in invalid {
        let config = agent_config(vec![anchor]);
        let Err(error) = NetworkClient::new(config) else {
            panic!("invalid anchor material must be refused");
        };
        assert_eq!(error.kind, NetworkErrorKind::InvalidConfiguration);
        assert_eq!(error.attempts, 0);
    }

    let connections = server.accepted();
    assert_eq!(connections, 0, "config failures precede any connection");
}

//! Serializable CLI/host settings for the shared HTTP transport.
//!
//! Policy and route syntax are checked when NetworkClient is constructed;
//! trust anchors are parsed before any network operation. Debug implementations
//! never print proxy credentials or certificate contents.

use std::collections::BTreeMap;
use std::fmt;

use ipnet::IpNet;
use reqwest::Certificate;
use serde::{Deserialize, Serialize};

use crate::network::{NetworkError, NetworkErrorKind};

/// Longest accepted module identifier, in bytes.
const MAX_MODULE_ID_LEN: usize = 128;
/// Upper bound for any single timeout (one hour).
const MAX_TIMEOUT_MILLIS: u64 = 3_600_000;
/// Upper bound for a backoff interval (one hour).
const MAX_INTERVAL_MILLIS: u64 = 3_600_000;
/// Upper bound for a request or response body (256 MiB).
const MAX_BODY_BYTES_CEILING: usize = 256 * 1024 * 1024;
const MAX_WORKER_THREADS: usize = 32;
const MAX_IN_FLIGHT_REQUESTS: usize = 128;
const MAX_IO_BUFFER_BYTES: usize = 1024 * 1024;
/// Upper bound for followed redirects.
const MAX_REDIRECTS_CEILING: usize = 32;
/// Upper bound for retries after the first attempt.
const MAX_RETRIES_CEILING: usize = 100;

fn invalid(detail: impl Into<String>) -> NetworkError {
    NetworkError::new(NetworkErrorKind::InvalidConfiguration, detail)
}

/// Whole-network configuration: policy, limits, and one entry per module.
///
/// Modules are addressed by id and default to a single `model` module running in
/// [`ModuleKind::Agent`] mode. A populated map is not required: hosts may keep it empty
/// while tools are registered lazily, and lookups then fail at use time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NetworkConfig {
    /// Initial strict-mode state for standalone clients; the host may share live
    /// security state instead. HTTP requires an explicit trusted host/IP network.
    pub strict_security: bool,
    /// Exact, normalized hosts permitted over plaintext HTTP. No wildcards.
    pub trusted_http_hosts: Vec<String>,
    /// IP-literal networks permitted over HTTP. DNS answers do not inherit CIDR trust.
    pub trusted_http_cidrs: Vec<IpNet>,
    /// Route used by modules whose `proxy` is `None`.
    pub default_proxy: ProxyRoute,
    /// Shared workers and per-transfer buffering across all modules.
    pub io: NetworkIoConfig,
    /// Hard ceilings applied to every request.
    pub limits: RequestLimits,
    /// Per-module overrides, keyed by module id.
    #[serde(default = "default_modules")]
    pub modules: BTreeMap<String, ModuleConfig>,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            strict_security: false,
            trusted_http_hosts: Vec::new(),
            trusted_http_cidrs: Vec::new(),
            default_proxy: ProxyRoute::default(),
            io: NetworkIoConfig::default(),
            limits: RequestLimits::default(),
            modules: default_modules(),
        }
    }
}

fn default_modules() -> BTreeMap<String, ModuleConfig> {
    let mut modules = BTreeMap::new();
    modules.insert("model".to_string(), ModuleConfig::agent());
    modules
}

impl NetworkConfig {
    /// Checks every field that can be judged without touching the network.
    ///
    /// No I/O; errors do not echo raw URLs, credentials or malformed identifiers.
    pub fn validate(&self) -> Result<(), NetworkError> {
        self.default_proxy.validate("default_proxy")?;
        super::policy::validate_proxy(&self.default_proxy)?;
        // `Network::module` is responsible for unknown ids; an empty map is legal here.
        self.io.validate()?;
        self.limits.validate()?;
        for host in &self.trusted_http_hosts {
            validate_trusted_host(host)?;
        }
        for (id, module) in &self.modules {
            validate_module_id(id)?;
            if let Some(proxy) = &module.proxy {
                proxy.validate(&format!("module {id:?}"))?;
                super::policy::validate_proxy(proxy)?;
            }
            module.retry.validate(id)?;
        }
        Ok(())
    }
}

/// One module's network behaviour.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModuleConfig {
    /// Whether the module runs as a plain tool or as an autonomous agent.
    pub kind: ModuleKind,
    /// Explicit route; `None` inherits [`NetworkConfig::default_proxy`].
    pub proxy: Option<ProxyRoute>,
    /// Effective only for agents. Tool identities always clamp retries to zero,
    /// including when loading older or permissively generated settings.
    pub retry: RetryPolicy,
    /// Extra roots trusted for this module only. Contents are never logged.
    pub additional_root_certificates: Vec<TrustAnchor>,
}

impl Default for ModuleConfig {
    fn default() -> Self {
        Self {
            kind: ModuleKind::Agent,
            proxy: None,
            retry: RetryPolicy::default(),
            additional_root_certificates: Vec::new(),
        }
    }
}

impl ModuleConfig {
    /// Tool module: no retries, so a tool call is never silently re-executed.
    pub fn tool() -> Self {
        Self {
            kind: ModuleKind::Tool,
            retry: RetryPolicy::none(),
            ..Self::default()
        }
    }

    /// Agent module: retries with the default policy.
    pub fn agent() -> Self {
        Self {
            kind: ModuleKind::Agent,
            ..Self::default()
        }
    }

    /// Resolves the `None` inherit case for callers that already know the default route.
    pub fn effective_proxy<'a>(&'a self, default: &'a ProxyRoute) -> &'a ProxyRoute {
        self.proxy.as_ref().unwrap_or(default)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleKind {
    Tool,
    Agent,
}

/// Retry timing and the failure classes worth retrying.
///
/// `max_retries` counts retries *after* the first attempt, so `0` means one attempt.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetryPolicy {
    pub max_retries: usize,
    pub initial_interval_millis: u64,
    pub max_interval_millis: u64,
    pub backoff: Backoff,
    pub jitter: bool,
    /// Honour Retry-After as a lower bound on the computed interval.
    pub respect_retry_after: bool,
    /// Retryable failure classes. Response bodies are excluded by default: a body that
    /// already arrived is usually malformed, not transient.
    #[serde(default = "default_retry_errors")]
    pub retry_errors: Vec<RetryErrorKind>,
    /// Retryable HTTP statuses, restricted to client/server errors by validation.
    #[serde(default = "default_retry_statuses")]
    pub retry_statuses: Vec<u16>,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            initial_interval_millis: 200,
            max_interval_millis: 5_000,
            backoff: Backoff::Exponential,
            jitter: true,
            respect_retry_after: true,
            retry_errors: default_retry_errors(),
            retry_statuses: default_retry_statuses(),
        }
    }
}

impl RetryPolicy {
    /// Single attempt, no retries. Timing fields keep their defaults for diagnostics.
    pub fn none() -> Self {
        Self {
            max_retries: 0,
            ..Self::default()
        }
    }

    fn validate(&self, module_id: &str) -> Result<(), NetworkError> {
        if self.max_retries > MAX_RETRIES_CEILING {
            return Err(invalid(format!(
                "module {module_id:?}: max_retries {} exceeds {MAX_RETRIES_CEILING}",
                self.max_retries
            )));
        }
        if self.initial_interval_millis > MAX_INTERVAL_MILLIS
            || self.max_interval_millis > MAX_INTERVAL_MILLIS
        {
            return Err(invalid(format!(
                "module {module_id:?}: retry intervals must not exceed {MAX_INTERVAL_MILLIS} ms"
            )));
        }
        if self.max_interval_millis < self.initial_interval_millis {
            return Err(invalid(format!(
                "module {module_id:?}: max_interval_millis {} is below initial_interval_millis {}",
                self.max_interval_millis, self.initial_interval_millis
            )));
        }
        if self.max_retries > 0
            && (self.initial_interval_millis == 0 || self.max_interval_millis == 0)
        {
            return Err(invalid(format!(
                "module {module_id:?}: retry intervals must be non-zero when retries are enabled"
            )));
        }
        for kind in &self.retry_errors {
            if !kind.is_retryable_by_policy() {
                return Err(invalid(format!(
                    "module {module_id:?}: retry error kind {kind:?} is not configurable"
                )));
            }
        }
        for status in &self.retry_statuses {
            if !(400..=599).contains(status) {
                return Err(invalid(format!(
                    "module {module_id:?}: retry status {status} must be within 400..=599"
                )));
            }
            if matches!(*status, 401 | 403 | 407) {
                return Err(invalid(format!(
                    "module {module_id:?}: retry status {status} is an authentication failure \
                     and must not be retried"
                )));
            }
        }
        Ok(())
    }
}

fn default_retry_errors() -> Vec<RetryErrorKind> {
    vec![
        RetryErrorKind::Connect,
        RetryErrorKind::Timeout,
        RetryErrorKind::Connection,
    ]
}

fn default_retry_statuses() -> Vec<u16> {
    vec![429, 502, 503, 504]
}

/// Backoff shape between attempts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backoff {
    Fixed,
    #[default]
    Exponential,
}

/// Failure classes a policy may retry.
///
/// TLS, certificate and cancellation failures are intentionally absent: they are
/// security or lifecycle decisions, not knobs a config file gets to turn on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryErrorKind {
    /// TCP/TLS handshake could not reach the peer.
    Connect,
    /// The request exceeded a configured timeout.
    Timeout,
    /// The connection dropped mid-request.
    Connection,
    /// The response body could not be read or decoded.
    ResponseBody,
    /// The proxy itself failed (bad CONNECT, proxy DNS failure, ...).
    Proxy,
}

impl RetryErrorKind {
    /// Whether a config file may select this class. Every variant is selectable today;
    /// the check exists so a future non-configurable class cannot be enabled silently.
    fn is_retryable_by_policy(&self) -> bool {
        matches!(
            self,
            RetryErrorKind::Connect
                | RetryErrorKind::Timeout
                | RetryErrorKind::Connection
                | RetryErrorKind::ResponseBody
                | RetryErrorKind::Proxy
        )
    }
}

/// Proxy route for a module.
///
/// The [`fmt::Debug`] implementation redacts the URL completely and reports only whether
/// credentials are present, so configuration structs can be logged without leaking a
/// password that somebody pasted into the URL.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProxyRoute {
    #[default]
    Direct,
    Proxy {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        username: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<String>,
    },
}

impl ProxyRoute {
    pub fn is_direct(&self) -> bool {
        matches!(self, ProxyRoute::Direct)
    }

    /// Structural checks only; the transport parses the URL and rejects embedded
    /// credentials.
    fn validate(&self, context: &str) -> Result<(), NetworkError> {
        match self {
            ProxyRoute::Direct => Ok(()),
            ProxyRoute::Proxy { url, .. } => {
                if url.is_empty() {
                    return Err(invalid(format!("{context}: proxy url must not be empty")));
                }
                if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
                    return Err(invalid(format!(
                        "{context}: proxy url must not contain whitespace or control characters"
                    )));
                }
                if !url.contains("://") {
                    return Err(invalid(format!(
                        "{context}: proxy url must include a scheme such as http://, https://, \
                         socks5:// or socks5h://"
                    )));
                }
                Ok(())
            }
        }
    }
}

impl fmt::Debug for ProxyRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProxyRoute::Direct => f.write_str("ProxyRoute::Direct"),
            ProxyRoute::Proxy {
                username, password, ..
            } => f
                .debug_struct("ProxyRoute::Proxy")
                .field("url", &"<redacted>")
                .field("username", &username.as_ref().map(|_| "<redacted>"))
                .field("password", &password.as_ref().map(|_| "<redacted>"))
                .finish(),
        }
    }
}

/// Additional root certificate, as submitted by a config file.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "format",
    content = "data",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum TrustAnchor {
    Pem(String),
    Der(Vec<u8>),
}

impl TrustAnchor {
    /// Parses the anchor into a reqwest certificate.
    ///
    /// The error deliberately discards parser output: mistakes in certificate material
    /// can echo fragments of the input, and configuration logs are shipped around.
    pub fn certificate(&self) -> Result<Certificate, NetworkError> {
        // reqwest defers rustls DER validation until ClientBuilder::build().
        // Validate here too so malformed/empty imports fail at this API boundary.
        let bad = || invalid("invalid additional root certificate");
        let certificates = match self {
            TrustAnchor::Pem(pem) => {
                if pem.len() > 1_048_576 {
                    return Err(bad());
                }
                rustls_pemfile::certs(&mut pem.as_bytes())
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| bad())?
            }
            TrustAnchor::Der(der) => {
                if der.len() > 1_048_576 {
                    return Err(bad());
                }
                vec![rustls::pki_types::CertificateDer::from(der.clone())]
            }
        };
        if certificates.is_empty() || certificates.len() > 64 {
            return Err(bad());
        }
        let mut roots = rustls::RootCertStore::empty();
        for certificate in certificates {
            roots.add(certificate).map_err(|_| bad())?;
        }
        match self {
            TrustAnchor::Pem(pem) => Certificate::from_pem(pem.as_bytes()),
            TrustAnchor::Der(der) => Certificate::from_der(der),
        }
        .map_err(|_| bad())
    }
}

impl fmt::Debug for TrustAnchor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TrustAnchor::Pem(pem) => write!(f, "TrustAnchor::Pem(len={})", pem.len()),
            TrustAnchor::Der(der) => write!(f, "TrustAnchor::Der(len={})", der.len()),
        }
    }
}

/// Shared I/O settings. Buffer sizes describe application-level chunks and do
/// not change the OS socket buffers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NetworkIoConfig {
    /// Tokio network worker threads owned by one NetworkClient.
    pub worker_threads: usize,
    /// Active logical requests, including retries and unconsumed open responses.
    pub max_in_flight_requests: usize,
    /// Target size of one encoded upload chunk, with one chunk queued ahead.
    pub upload_buffer_bytes: usize,
    /// Maximum bytes delivered in one response chunk.
    pub download_buffer_bytes: usize,
    /// Maximum wait for the next response data while a body read is pending.
    pub stream_idle_timeout_millis: u64,
    /// Finite lifetime for explicitly opened SSE event connections (up to 24h).
    /// Ordinary HTTP requests continue to use RequestLimits.
    pub event_stream_lifetime_millis: u64,
    /// Idle budget for long-lived event streams, independent of ordinary bodies.
    pub event_stream_idle_timeout_millis: u64,
}

impl Default for NetworkIoConfig {
    fn default() -> Self {
        Self {
            worker_threads: 2,
            max_in_flight_requests: 16,
            upload_buffer_bytes: 16 * 1024,
            download_buffer_bytes: 16 * 1024,
            stream_idle_timeout_millis: 30_000,
            event_stream_lifetime_millis: 3_600_000,
            event_stream_idle_timeout_millis: 300_000,
        }
    }
}

impl NetworkIoConfig {
    fn validate(&self) -> Result<(), NetworkError> {
        for (name, value, ceiling) in [
            ("worker_threads", self.worker_threads, MAX_WORKER_THREADS),
            (
                "max_in_flight_requests",
                self.max_in_flight_requests,
                MAX_IN_FLIGHT_REQUESTS,
            ),
            (
                "upload_buffer_bytes",
                self.upload_buffer_bytes,
                MAX_IO_BUFFER_BYTES,
            ),
            (
                "download_buffer_bytes",
                self.download_buffer_bytes,
                MAX_IO_BUFFER_BYTES,
            ),
        ] {
            if !(1..=ceiling).contains(&value) {
                return Err(invalid(format!("io.{name} must be in 1..={ceiling}")));
            }
        }
        if !(1..=MAX_TIMEOUT_MILLIS).contains(&self.stream_idle_timeout_millis) {
            return Err(invalid(format!(
                "io.stream_idle_timeout_millis must be in 1..={MAX_TIMEOUT_MILLIS}"
            )));
        }
        if !(1..=86_400_000).contains(&self.event_stream_lifetime_millis) {
            return Err(invalid(
                "io.event_stream_lifetime_millis must be in 1..=86400000",
            ));
        }
        if !(1..=MAX_TIMEOUT_MILLIS).contains(&self.event_stream_idle_timeout_millis) {
            return Err(invalid(
                "io.event_stream_idle_timeout_millis must be in 1..=3600000",
            ));
        }
        Ok(())
    }
}

/// Per-request ceilings. All values must stay finite: an "unlimited" limit is a bug.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RequestLimits {
    pub connect_timeout_millis: u64,
    pub request_timeout_millis: u64,
    /// Ceiling for the whole operation, including retries.
    pub total_timeout_millis: u64,
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
    /// Redirects followed; `0` disables redirects entirely.
    pub max_redirects: usize,
}

impl Default for RequestLimits {
    fn default() -> Self {
        Self {
            connect_timeout_millis: 20_000,
            request_timeout_millis: 120_000,
            total_timeout_millis: 180_000,
            max_request_bytes: 8 * 1024 * 1024,
            max_response_bytes: 8 * 1024 * 1024,
            max_redirects: 5,
        }
    }
}

impl RequestLimits {
    fn validate(&self) -> Result<(), NetworkError> {
        for (name, value) in [
            ("connect_timeout_millis", self.connect_timeout_millis),
            ("request_timeout_millis", self.request_timeout_millis),
            ("total_timeout_millis", self.total_timeout_millis),
        ] {
            if value == 0 {
                return Err(invalid(format!("limits.{name} must be greater than zero")));
            }
            if value > MAX_TIMEOUT_MILLIS {
                return Err(invalid(format!(
                    "limits.{name} {value} exceeds {MAX_TIMEOUT_MILLIS}"
                )));
            }
        }
        if self.total_timeout_millis < self.request_timeout_millis {
            return Err(invalid(format!(
                "limits.total_timeout_millis {} must cover request_timeout_millis {}",
                self.total_timeout_millis, self.request_timeout_millis
            )));
        }
        for (name, value) in [
            ("max_request_bytes", self.max_request_bytes),
            ("max_response_bytes", self.max_response_bytes),
        ] {
            if !(1..=MAX_BODY_BYTES_CEILING).contains(&value) {
                return Err(invalid(format!(
                    "limits.{name} must be in 1..={MAX_BODY_BYTES_CEILING}"
                )));
            }
        }
        if self.max_redirects > MAX_REDIRECTS_CEILING {
            return Err(invalid(format!(
                "limits.max_redirects {} exceeds {MAX_REDIRECTS_CEILING}",
                self.max_redirects
            )));
        }
        Ok(())
    }
}

fn validate_module_id(id: &str) -> Result<(), NetworkError> {
    if id.is_empty() {
        return Err(invalid("module id must not be empty"));
    }
    if id.len() > MAX_MODULE_ID_LEN {
        return Err(invalid(format!(
            "module id is longer than {MAX_MODULE_ID_LEN} bytes"
        )));
    }
    let valid = id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if !valid {
        return Err(invalid(
            "module id may contain only ASCII letters, digits, '_', '-' and '.'",
        ));
    }
    Ok(())
}

/// Rejects entries that the host security policy would refuse anyway (empty entries,
/// controls, wildcards, URL parts, ports). Canonicalization itself stays in `policy`.
fn validate_trusted_host(host: &str) -> Result<(), NetworkError> {
    if !host.is_ascii() {
        return Err(invalid("trusted host entry must be ASCII (use punycode)"));
    }
    super::policy::canonical_trusted_host(host).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> NetworkConfig {
        serde_json::from_str(json).expect("config should deserialize")
    }

    /// Builds a config, applies a mutation, and returns it. Keeping mutations inside a
    /// closure avoids the `let mut x = Default::default(); x.field = ...` shape.
    fn config_with(edit: impl FnOnce(&mut NetworkConfig)) -> NetworkConfig {
        let mut config = NetworkConfig::default();
        edit(&mut config);
        config
    }

    fn model_retry_mut(config: &mut NetworkConfig) -> &mut RetryPolicy {
        let module = config.modules.get_mut("model").expect("model module");
        &mut module.retry
    }

    #[test]
    fn defaults_match_the_documented_contract() {
        let config = NetworkConfig::default();
        assert!(!config.strict_security);
        assert!(config.trusted_http_hosts.is_empty());
        assert!(config.trusted_http_cidrs.is_empty());
        assert_eq!(config.default_proxy, ProxyRoute::Direct);
        assert_eq!(config.limits.connect_timeout_millis, 20_000);
        assert_eq!(config.limits.request_timeout_millis, 120_000);
        assert_eq!(config.limits.total_timeout_millis, 180_000);
        assert_eq!(config.limits.max_response_bytes, 8 * 1024 * 1024);
        assert_eq!(config.limits.max_redirects, 5);

        assert_eq!(config.modules.len(), 1);
        let model = config.modules.get("model").expect("model module");
        assert_eq!(model.kind, ModuleKind::Agent);
        assert!(model.proxy.is_none());
        assert_eq!(model.retry, RetryPolicy::default());
        assert!(model.additional_root_certificates.is_empty());
        assert!(config.validate().is_ok());
    }

    #[test]
    fn retry_defaults_cover_transport_failures_but_not_bodies() {
        let retry = RetryPolicy::default();
        assert_eq!(retry.max_retries, 3);
        assert_eq!(retry.initial_interval_millis, 200);
        assert_eq!(retry.max_interval_millis, 5_000);
        assert_eq!(retry.backoff, Backoff::Exponential);
        assert!(retry.jitter);
        assert!(retry.respect_retry_after);
        assert_eq!(
            retry.retry_errors,
            [
                RetryErrorKind::Connect,
                RetryErrorKind::Timeout,
                RetryErrorKind::Connection,
            ]
        );
        assert!(!retry.retry_errors.contains(&RetryErrorKind::ResponseBody));
        assert_eq!(retry.retry_statuses, [429, 502, 503, 504]);
    }

    #[test]
    fn tool_module_disables_retries_and_keeps_other_defaults() {
        let tool = ModuleConfig::tool();
        assert_eq!(tool.kind, ModuleKind::Tool);
        assert_eq!(tool.retry.max_retries, 0);
        assert_eq!(tool.retry.initial_interval_millis, 200);
        assert_eq!(tool.retry.max_interval_millis, 5_000);
        assert!(tool.proxy.is_none());

        let agent = ModuleConfig::agent();
        assert_eq!(agent.kind, ModuleKind::Agent);
        assert_eq!(agent.retry, RetryPolicy::default());
        assert!(agent.proxy.is_none());
    }

    #[test]
    fn none_policy_is_a_single_attempt() {
        let policy = RetryPolicy::none();
        assert_eq!(policy.max_retries, 0);
        assert_eq!(policy.retry_statuses, RetryPolicy::default().retry_statuses);
        assert!(policy.validate("model").is_ok());
    }

    #[test]
    fn empty_json_uses_defaults_including_the_model_module() {
        assert_eq!(parse("{}"), NetworkConfig::default());

        let partial = parse(r#"{"limits":{},"default_proxy":{"mode":"direct"}}"#);
        assert_eq!(partial, NetworkConfig::default());
    }

    #[test]
    fn explicit_empty_modules_stays_empty() {
        let config = parse(r#"{"modules":{}}"#);
        assert!(config.modules.is_empty());
        assert!(config.validate().is_ok());
    }

    #[test]
    fn unknown_fields_are_rejected_everywhere() {
        assert!(serde_json::from_str::<NetworkConfig>(r#"{"bogus":1}"#).is_err());
        let limits = r#"{"limits":{"max_bogus":1}}"#;
        assert!(serde_json::from_str::<NetworkConfig>(limits).is_err());
        let retry = r#"{"modules":{"model":{"retry":{"max_retries":1,"wild":true}}}}"#;
        assert!(serde_json::from_str::<NetworkConfig>(retry).is_err());
        let cidrs = r#"{"trusted_http_cidrs":["not-a-cidr"]}"#;
        assert!(serde_json::from_str::<NetworkConfig>(cidrs).is_err());
    }

    #[test]
    fn module_serde_roundtrip_preserves_proxy_and_anchors() {
        let json = r#"{
            "strict_security": true,
            "trusted_http_hosts": ["localhost"],
            "trusted_http_cidrs": ["10.0.0.0/8", "fd00::/8"],
            "default_proxy": {"mode": "direct"},
            "limits": {
                "connect_timeout_millis": 1000,
                "request_timeout_millis": 2000,
                "total_timeout_millis": 4000,
                "max_response_bytes": 1048576,
                "max_redirects": 0
            },
            "modules": {
                "model": {"kind": "agent"},
                "search": {
                    "kind": "tool",
                    "proxy": {
                        "mode": "proxy",
                        "url": "socks5h://proxy.internal:1080",
                        "username": "svc",
                        "password": "p"
                    },
                    "retry": {
                        "max_retries": 1,
                        "initial_interval_millis": 100,
                        "max_interval_millis": 100,
                        "backoff": "fixed",
                        "jitter": false,
                        "respect_retry_after": false,
                        "retry_errors": ["connect", "proxy", "response_body"],
                        "retry_statuses": [500, 429]
                    },
                    "additional_root_certificates": [
                        {"format": "pem", "data": "-----BEGIN CERTIFICATE-----"},
                        {"format": "der", "data": [48, 130]}
                    ]
                }
            }
        }"#;
        let config: NetworkConfig = serde_json::from_str(json).expect("deserialize");
        assert!(config.strict_security);
        assert_eq!(config.trusted_http_hosts, ["localhost".to_string()]);
        assert_eq!(
            config.trusted_http_cidrs,
            [
                "10.0.0.0/8".parse::<IpNet>().unwrap(),
                "fd00::/8".parse::<IpNet>().unwrap(),
            ]
        );
        assert_eq!(config.limits.max_redirects, 0);

        let search = config.modules.get("search").expect("search module");
        assert_eq!(search.kind, ModuleKind::Tool);
        assert_eq!(search.retry.backoff, Backoff::Fixed);
        assert!(!search.retry.jitter);
        assert_eq!(
            search.retry.retry_errors,
            [
                RetryErrorKind::Connect,
                RetryErrorKind::Proxy,
                RetryErrorKind::ResponseBody,
            ]
        );
        assert_eq!(search.additional_root_certificates.len(), 2);
        assert!(config.validate().is_ok());

        let encoded = serde_json::to_string(&config).expect("serialize");
        let decoded: NetworkConfig = serde_json::from_str(&encoded).expect("roundtrip");
        assert_eq!(decoded, config);
    }

    #[test]
    fn retry_fields_default_independently_of_the_container() {
        let config = parse(r#"{"modules":{"model":{"retry":{"max_retries":1}}}}"#);
        let retry = &config.modules["model"].retry;
        assert_eq!(retry.max_retries, 1);
        assert_eq!(retry.retry_statuses, [429, 502, 503, 504]);
        assert_eq!(retry.retry_errors.len(), 3);
        assert!(retry.validate("model").is_ok());
    }

    #[test]
    fn proxy_route_serializes_with_mode_tag() {
        let direct = serde_json::to_string(&ProxyRoute::Direct).unwrap();
        assert_eq!(direct, r#"{"mode":"direct"}"#);

        let proxy = ProxyRoute::Proxy {
            url: "https://proxy.internal:3128".into(),
            username: Some("u".into()),
            password: None,
        };
        let value: serde_json::Value = serde_json::to_value(&proxy).unwrap();
        assert_eq!(value["mode"], "proxy");
        assert_eq!(value["url"], "https://proxy.internal:3128");
        assert_eq!(value["username"], "u");
        assert!(value.get("password").is_none());

        let bad = r#"{"mode":"http_proxy","url":"x"}"#;
        assert!(serde_json::from_str::<ProxyRoute>(bad).is_err());
    }

    #[test]
    fn proxy_debug_redacts_url_and_credentials() {
        let proxy = ProxyRoute::Proxy {
            url: "socks5h://user:secret-token@proxy.internal:1080".into(),
            username: Some("svc".into()),
            password: Some("hunter2".into()),
        };
        let rendered = format!("{proxy:?}");
        for leak in ["secret-token", "hunter2", "svc", "proxy.internal"] {
            assert!(!rendered.contains(leak), "{rendered} leaked {leak}");
        }
        assert!(rendered.contains("<redacted>"));
        assert_eq!(format!("{:?}", ProxyRoute::Direct), "ProxyRoute::Direct");

        let anonymous = ProxyRoute::Proxy {
            url: "http://proxy.internal:3128".into(),
            username: None,
            password: None,
        };
        let rendered = format!("{anonymous:?}");
        assert!(!rendered.contains("proxy.internal"));
    }

    #[test]
    fn trust_anchor_debug_shows_lengths_only() {
        let pem = TrustAnchor::Pem("-----BEGIN".into());
        assert_eq!(format!("{pem:?}"), "TrustAnchor::Pem(len=10)");
        let der = TrustAnchor::Der(vec![0x30, 0x82, 0x01]);
        assert_eq!(format!("{der:?}"), "TrustAnchor::Der(len=3)");
    }

    #[test]
    fn trust_anchor_serde_uses_format_tag_and_data_content() {
        let pem = TrustAnchor::Pem("-----BEGIN CERTIFICATE-----".into());
        let value: serde_json::Value = serde_json::to_value(&pem).unwrap();
        assert_eq!(value["format"], "pem");
        assert_eq!(value["data"], "-----BEGIN CERTIFICATE-----");

        let der = TrustAnchor::Der(vec![48, 130]);
        let value: serde_json::Value = serde_json::to_value(&der).unwrap();
        assert_eq!(value["format"], "der");
        assert_eq!(value["data"][0], 48);
        assert_eq!(serde_json::from_value::<TrustAnchor>(value).unwrap(), der);

        let missing_data = r#"{"format":"pem"}"#;
        assert!(serde_json::from_str::<TrustAnchor>(missing_data).is_err());
        let unknown_format = r#"{"format":"p12","data":[]}"#;
        assert!(serde_json::from_str::<TrustAnchor>(unknown_format).is_err());
    }

    #[test]
    fn invalid_certificate_material_reports_invalid_configuration() {
        assert!(TrustAnchor::Pem("not a certificate".into())
            .certificate()
            .is_err());
        assert!(TrustAnchor::Der(Vec::new()).certificate().is_err());
    }

    #[test]
    fn module_ids_must_be_bounded_ascii_identifiers() {
        let config = config_with(|c| {
            c.modules.insert("tool.v2-a_b".into(), ModuleConfig::tool());
        });
        assert!(config.validate().is_ok());

        let bad = [
            "",
            "has space",
            "has/slash",
            "emoji-\u{1f431}",
            "tab\there",
            "w\u{f6}rld",
        ];
        for id in bad {
            let config = config_with(|c| {
                c.modules.insert(id.into(), ModuleConfig::tool());
            });
            assert!(config.validate().is_err(), "accepted {id:?}");
        }

        let too_long = config_with(|c| {
            c.modules.insert("a".repeat(129), ModuleConfig::tool());
        });
        assert!(too_long.validate().is_err());

        let longest = config_with(|c| {
            c.modules.insert("a".repeat(128), ModuleConfig::tool());
        });
        assert!(longest.validate().is_ok());
    }

    #[test]
    fn io_settings_default_and_validate_independently() {
        let old = parse(r#"{"limits":{"max_response_bytes":64}}"#);
        assert_eq!(old.io, NetworkIoConfig::default());
        assert_eq!(old.limits.max_request_bytes, 8 * 1024 * 1024);
        assert_eq!(old.limits.max_response_bytes, 64);
        let tuned = parse(r#"{"io":{"worker_threads":4,"upload_buffer_bytes":8192}}"#);
        assert_eq!(tuned.io.worker_threads, 4);
        assert_eq!(tuned.io.upload_buffer_bytes, 8192);
        assert_eq!(tuned.io.download_buffer_bytes, 16 * 1024);
        assert!(tuned.validate().is_ok());
        assert!(serde_json::from_str::<NetworkConfig>(r#"{"io":{"upload_bytes":500}}"#).is_err());

        let invalid_configs = [
            config_with(|c| c.io.worker_threads = 0),
            config_with(|c| c.io.max_in_flight_requests = MAX_IN_FLIGHT_REQUESTS + 1),
            config_with(|c| c.io.upload_buffer_bytes = MAX_IO_BUFFER_BYTES + 1),
            config_with(|c| c.io.download_buffer_bytes = 0),
            config_with(|c| c.io.stream_idle_timeout_millis = MAX_TIMEOUT_MILLIS + 1),
            config_with(|c| c.limits.max_request_bytes = 0),
        ];
        for config in invalid_configs {
            assert_eq!(
                config.validate().unwrap_err().kind,
                NetworkErrorKind::InvalidConfiguration
            );
        }
    }

    #[test]
    fn limits_reject_zero_and_unbounded_values() {
        let zero_connect = config_with(|c| c.limits.connect_timeout_millis = 0);
        assert!(zero_connect.validate().is_err());

        let zero_request = config_with(|c| c.limits.request_timeout_millis = 0);
        assert!(zero_request.validate().is_err());

        let zero_total = config_with(|c| c.limits.total_timeout_millis = 0);
        assert!(zero_total.validate().is_err());

        let zero_body = config_with(|c| c.limits.max_response_bytes = 0);
        assert!(zero_body.validate().is_err());

        let huge_body = config_with(|c| {
            c.limits.max_response_bytes = MAX_BODY_BYTES_CEILING + 1;
        });
        assert!(huge_body.validate().is_err());

        let huge_timeout = config_with(|c| {
            c.limits.request_timeout_millis = MAX_TIMEOUT_MILLIS + 1;
        });
        assert!(huge_timeout.validate().is_err());

        let many_redirects = config_with(|c| {
            c.limits.max_redirects = MAX_REDIRECTS_CEILING + 1;
        });
        assert!(many_redirects.validate().is_err());

        let no_redirects = config_with(|c| c.limits.max_redirects = 0);
        assert!(no_redirects.validate().is_ok());

        let total_below_request = config_with(|c| {
            c.limits.request_timeout_millis = 2_000;
            c.limits.total_timeout_millis = 1_000;
        });
        assert!(total_below_request.validate().is_err());
    }

    #[test]
    fn retry_policy_bounds_are_enforced() {
        let too_many = config_with(|c| {
            model_retry_mut(c).max_retries = MAX_RETRIES_CEILING + 1;
        });
        assert!(too_many.validate().is_err());

        let ceiling = config_with(|c| model_retry_mut(c).max_retries = MAX_RETRIES_CEILING);
        assert!(ceiling.validate().is_ok());

        let inverted = config_with(|c| {
            let retry = model_retry_mut(c);
            retry.initial_interval_millis = 600;
            retry.max_interval_millis = 500;
        });
        assert!(inverted.validate().is_err());

        let zero_initial = config_with(|c| model_retry_mut(c).initial_interval_millis = 0);
        assert!(zero_initial.validate().is_err());

        // Zero intervals are tolerated when retries are disabled.
        let disabled = config_with(|c| {
            c.modules.insert("tool".into(), ModuleConfig::tool());
            let module = c.modules.get_mut("tool").expect("tool module");
            module.retry.initial_interval_millis = 0;
            module.retry.max_interval_millis = 0;
        });
        assert!(disabled.validate().is_ok());
    }

    #[test]
    fn retry_statuses_reject_auth_and_out_of_range_codes() {
        let accepted = config_with(|c| {
            model_retry_mut(c).retry_statuses = vec![400, 429, 500, 599];
        });
        assert!(accepted.validate().is_ok());

        for status in [399u16, 600, 0, 100] {
            let config = config_with(|c| model_retry_mut(c).retry_statuses = vec![status]);
            assert!(config.validate().is_err(), "accepted status {status}");
        }

        for forbidden in [401u16, 403] {
            let config = config_with(|c| model_retry_mut(c).retry_statuses = vec![forbidden]);
            assert!(config.validate().is_err(), "accepted status {forbidden}");
        }
    }

    #[test]
    fn proxy_routes_are_checked_structurally() {
        let empty_url = config_with(|c| {
            c.modules.get_mut("model").expect("model module").proxy = Some(ProxyRoute::Proxy {
                url: String::new(),
                username: None,
                password: None,
            });
        });
        assert!(empty_url.validate().is_err());

        let spaced_url = config_with(|c| {
            c.modules.get_mut("model").expect("model module").proxy = Some(ProxyRoute::Proxy {
                url: "http://proxy .internal".into(),
                username: None,
                password: None,
            });
        });
        assert!(spaced_url.validate().is_err());

        let no_scheme = config_with(|c| {
            c.modules.get_mut("model").expect("model module").proxy = Some(ProxyRoute::Proxy {
                url: "proxy.internal:3128".into(),
                username: None,
                password: None,
            });
        });
        assert!(no_scheme.validate().is_err());

        let network_default = config_with(|c| {
            c.default_proxy = ProxyRoute::Proxy {
                url: "http://proxy.internal:3128".into(),
                username: Some("u".into()),
                password: Some("p".into()),
            };
        });
        assert!(network_default.validate().is_ok());
    }

    #[test]
    fn trusted_hosts_reject_wildcards_urls_and_controls() {
        let bad_hosts = [
            "",
            "*.example.com",
            "https://example.com",
            "user@example.com",
            "exa mple.com",
            "exa\0mple.com",
            "localhost:8080",
            "example.com\\evil",
        ];
        for host in bad_hosts {
            let config = config_with(|c| c.trusted_http_hosts = vec![host.into()]);
            assert!(config.validate().is_err(), "accepted {host:?}");
        }

        let unicode = config_with(|c| c.trusted_http_hosts = vec!["例.example".into()]);
        assert!(unicode.validate().is_err());

        let good = config_with(|c| {
            c.trusted_http_hosts = vec![
                "localhost".into(),
                "127.0.0.1".into(),
                "[::1]".into(),
                "fd00::1".into(),
                "api.example.com".into(),
            ];
        });
        assert!(good.validate().is_ok());
    }

    #[test]
    fn effective_proxy_inherits_the_default_route() {
        let default = ProxyRoute::Proxy {
            url: "socks5://proxy.internal:1080".into(),
            username: None,
            password: None,
        };
        let inherited = ModuleConfig::agent();
        assert_eq!(inherited.effective_proxy(&default), &default);

        let explicit = ModuleConfig {
            proxy: Some(ProxyRoute::Direct),
            ..ModuleConfig::tool()
        };
        assert_eq!(explicit.effective_proxy(&default), &ProxyRoute::Direct);
        assert!(ModuleConfig::tool().proxy.is_none());
    }

    #[test]
    fn validation_does_not_panic_on_extreme_values() {
        let extreme = config_with(|c| {
            c.limits.connect_timeout_millis = u64::MAX;
            c.limits.request_timeout_millis = u64::MAX;
            c.limits.total_timeout_millis = u64::MAX;
            c.limits.max_response_bytes = usize::MAX;
            c.limits.max_redirects = usize::MAX;
            c.trusted_http_hosts = vec!["a".repeat(4096)];
            c.trusted_http_cidrs = vec!["0.0.0.0/0".parse::<IpNet>().unwrap()];
            let retry = model_retry_mut(c);
            retry.max_retries = usize::MAX;
            retry.initial_interval_millis = u64::MAX;
            retry.max_interval_millis = u64::MAX;
            retry.retry_statuses = vec![u16::MAX];
        });
        assert!(extreme.validate().is_err());
    }
}

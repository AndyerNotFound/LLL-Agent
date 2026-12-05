//! Host-controlled HTTP transport shared by model adapters and tools.
//!
//! Register a stable module ID in [`NetworkConfig::modules`] before binding a
//! [`ModuleClient`]. Request arguments cannot promote a tool into an agent or
//! replace its proxy, trust anchors, or retry policy. This is a cooperative API
//! boundary, not a sandbox for arbitrary native code.
//!
//! Strict mode accepts HTTPS with normal certificate/hostname verification, or
//! HTTP to explicitly trusted exact hosts/IP literals. CIDRs deliberately match
//! IP literals only: a DNS answer (especially one resolved by a proxy) is not
//! proof of membership in a trusted network. Configure a hostname explicitly
//! when it is trusted. No private/loopback address is implicitly trusted.
//!
//! Blocking I/O is bounded by request/deadline timeouts. Cancellation interrupts
//! backoff and prevents further attempts/hops, but an in-flight blocking socket
//! operation may run until its current timeout. Hosts can share
//! [`StrictSecurityMode`] with their security module to gate subsequent sends.
//!
//! [`ModuleClient::execute_streaming`] delivers a 2xx body to a caller callback as
//! bytes arrive, without changing that blocking model: an in-flight socket read may
//! still block until its timeout, so this is incremental delivery, not hard
//! interruption of a blocked socket. Once a chunk has been delivered the request is
//! never retried, and a per-request attempt cap keeps a shared cancellation deadline
//! across modules from multiplying retries.
//!
//! # CLI/host configuration
//!
//! ```
//! use lll_agent_loop::network::{ModuleConfig, NetworkClient, NetworkConfig, ProxyRoute};
//! let mut settings: NetworkConfig = serde_json::from_str(r#"{
//!   "strict_security": true,
//!   "trusted_http_hosts": ["localhost"],
//!   "modules": {
//!     "model": { "kind": "agent", "retry": {
//!       "max_retries": 2, "initial_interval_millis": 250,
//!       "retry_errors": ["connect", "timeout"], "retry_statuses": [429, 503]
//!     }}
//!   }
//! }"#)?;
//! settings.modules.insert("web-search".into(), ModuleConfig {
//!     proxy: Some(ProxyRoute::Proxy {
//!         url: "socks5h://127.0.0.1:1080".into(), username: None, password: None,
//!     }),
//!     ..ModuleConfig::tool()
//! });
//! let network = NetworkClient::new(settings)?;
//! let search = network.tool_module("web-search")?; // always zero retries
//! network.security_mode().set_enabled(true); // same handle can belong to the host
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! Retry counts exclude the initial attempt. Final non-success HTTP statuses are
//! returned as responses (with `attempts`); policy/transport failures are errors.
//! PEM/DER anchors extend WebPKI roots for their module only, and also apply to
//! that module's HTTPS proxy. Hostname and validity checks always remain enabled.

mod client;
mod config;
mod error;
mod exchange;
mod policy;
mod request;
mod retry;
pub mod sse;

pub use client::{ModuleClient, NetworkClient, StrictSecurityMode};
pub use config::{
    Backoff, ModuleConfig, ModuleKind, NetworkConfig, ProxyRoute, RequestLimits, RetryErrorKind,
    RetryPolicy, TrustAnchor,
};
pub use error::{NetworkError, NetworkErrorKind};
pub use request::{NetworkRequest, NetworkResponse};
pub use reqwest::{header, Method, StatusCode, Url};
pub use sse::{Frame, Framer, MAX_EVENT_BYTES};

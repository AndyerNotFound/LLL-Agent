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
//! Each client shares one network runtime across its registered modules.
//! Use [`ModuleClient::open_stream`] to pull response chunks or
//! [`ModuleClient::execute`] to collect a complete response. Cancellation and
//! deadlines cover admission, backoff, sends, and active reads. Dropping an
//! open response releases its request slot. Network workers and application
//! chunk sizes are configurable in [`NetworkIoConfig`]. Hosts can share
//! [`StrictSecurityMode`] with their security module to gate subsequent sends.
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
mod runtime;
mod stream;
mod upload;

pub use client::{ModuleClient, NetworkClient, StrictSecurityMode};
pub use config::{
    Backoff, ModuleConfig, ModuleKind, NetworkConfig, NetworkIoConfig, ProxyRoute, RequestLimits,
    RetryErrorKind, RetryPolicy, TrustAnchor,
};
pub use error::{NetworkError, NetworkErrorKind};
pub use request::{NetworkRequest, NetworkResponse};
pub use reqwest::{header, Method, StatusCode, Url};
pub use stream::NetworkStreamResponse;

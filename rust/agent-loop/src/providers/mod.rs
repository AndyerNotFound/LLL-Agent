//! Provider configuration, native protocol adapters and explicit model routing.
//!
//! Adapters describe requests; only the host-owned network module sends them.
//! Credentials are resolved once when a router is built. Configuration changes
//! take effect for a new runtime, never halfway through an active model call.

pub mod codecs;
pub mod config;
mod credentials;
pub mod protocol;
mod router;
pub mod store;

pub use config::{
    KeyConfig, ProviderConfig, ProvidersConfig, RouteConfig, RouteTarget, SecretSource,
    SelectionStrategy,
};
pub use protocol::Protocol;
pub use router::ProviderRouter;

/// Intentionally redacted: parser, transport and upstream bodies are not attached.
#[derive(Clone, Debug)]
pub struct ProviderError {
    detail: String,
}

impl ProviderError {
    pub fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for ProviderError {}

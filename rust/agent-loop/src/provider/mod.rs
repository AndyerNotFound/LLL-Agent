//! Provider routing and protocol adapters.
//!
//! Providers translate their native wire protocol into [`crate::model::Reply`].
//! [`ProviderRouter`] selects one named provider and may fall through to an ordered
//! backup list only for transient/rate-limit failures that happen before visible text.
//! Once a stream emits text, its provider is pinned for that turn. Network policy is
//! bound by each adapter to a host-registered `Agent` network module.

mod anthropic;
mod gemini;
mod sse;

pub use anthropic::AnthropicClient;
pub use gemini::GeminiClient;

use crate::config::AgentConfig;
use crate::model::{ModelClient, ModelCompletion, ModelContext, ModelFailure, ModelFailureKind, Reply};
use crate::network::{NetworkClient, NetworkError, NetworkErrorKind, NetworkResponse, NetworkStreamResponse, StatusCode};
use crate::tool::CancellationToken;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// A provider router built from named protocol adapters.
///
/// Provider IDs and fallback order are immutable for the router lifetime. This keeps a
/// single generation deterministic while letting a host construct a different router or
/// call [`ProviderRouter::with_primary`] when the user explicitly changes the route.
pub struct ProviderRouter {
    primary: String,
    fallbacks: Vec<String>,
    providers: BTreeMap<String, Arc<dyn ModelClient>>,
}

impl ProviderRouter {
    /// Create a router. The primary and all fallbacks must reference registered providers;
    /// duplicate IDs (including the primary repeated as a fallback) are rejected.
    pub fn new(
        primary: impl Into<String>,
        fallbacks: Vec<String>,
        providers: BTreeMap<String, Arc<dyn ModelClient>>,
    ) -> Result<Self, String> {
        let primary = primary.into();
        if primary.trim().is_empty() || !providers.contains_key(&primary) {
            return Err("default provider is not registered".into());
        }
        let mut seen = BTreeSet::new();
        seen.insert(primary.clone());
        for fallback in &fallbacks {
            if fallback.trim().is_empty() || !providers.contains_key(fallback) {
                return Err("fallback provider is not registered".into());
            }
            if !seen.insert(fallback.clone()) {
                return Err("provider route contains a duplicate".into());
            }
        }
        if providers.keys().any(|id| id.trim().is_empty()) {
            return Err("provider ID must be nonempty".into());
        }
        Ok(Self {
            primary,
            fallbacks,
            providers,
        })
    }

    /// Clone the route with a user-selected primary. The configured fallback list is
    /// retained, except that a selected provider is removed from it to avoid duplicate use.
    pub fn with_primary(&self, primary: &str) -> Result<Self, String> {
        if !self.providers.contains_key(primary) {
            return Err("selected provider is not registered".into());
        }
        let fallbacks = self
            .fallbacks
            .iter()
            .filter(|id| id.as_str() != primary)
            .cloned()
            .collect();
        Self::new(primary, fallbacks, self.providers.clone())
    }

    pub fn primary_provider(&self) -> &str {
        &self.primary
    }

    pub fn fallback_providers(&self) -> &[String] {
        &self.fallbacks
    }

    pub fn provider_ids(&self) -> impl Iterator<Item = &str> {
        self.providers.keys().map(String::as_str)
    }

    fn route(&self) -> impl Iterator<Item = (&str, &Arc<dyn ModelClient>)> {
        std::iter::once(self.primary.as_str())
            .chain(self.fallbacks.iter().map(String::as_str))
            .map(|id| (id, &self.providers[id]))
    }

    fn complete_route(
        &self,
        messages: &[crate::model::Message],
        tools: &[Value],
        config: &AgentConfig,
        context: &ModelContext<'_>,
        mut sink: Option<&mut dyn FnMut(&str) -> std::io::Result<()>>,
    ) -> Result<ModelCompletion, ModelFailure> {
        let mut spent_retries = 0usize;
        let mut last_failure = None;
        let route_len = 1 + self.fallbacks.len();
        for (index, (id, provider)) in self.route().enumerate() {
            let mut emitted_text = false;
            let result = if let Some(on_delta) = sink.as_deref_mut() {
                provider.complete_with_deltas(
                    messages,
                    tools,
                    config,
                    context,
                    &mut |delta| {
                        if !delta.is_empty() {
                            emitted_text = true;
                        }
                        on_delta(delta)
                    },
                )
            } else {
                provider.complete_with_context(messages, tools, config, context)
            };
            match result {
                Ok(mut completion) => {
                    completion.retries = completion.retries.saturating_add(spent_retries);
                    return Ok(completion);
                }
                Err(error) => {
                    let retryable = matches!(
                        error.kind,
                        ModelFailureKind::Transient | ModelFailureKind::RateLimit
                    );
                    spent_retries = spent_retries.saturating_add(error.retries);
                    if !retryable || emitted_text || index + 1 == route_len {
                        return Err(error.with_retries(spent_retries));
                    }
                    // Count provider failover as one logical retry in RunResult.
                    spent_retries = spent_retries.saturating_add(1);
                    last_failure = Some(error);
                    let _ = id; // Keep the selected ID available for debugger inspection.
                }
            }
        }
        Err(last_failure.unwrap_or_else(|| {
            ModelFailure::new(ModelFailureKind::Fatal, "provider route is empty")
        }))
    }
}

impl ModelClient for ProviderRouter {
    fn manages_network_retries(&self) -> bool {
        true
    }

    fn complete_with_context(
        &self,
        messages: &[crate::model::Message],
        tools: &[Value],
        config: &AgentConfig,
        context: &ModelContext<'_>,
    ) -> Result<ModelCompletion, ModelFailure> {
        self.complete_route(messages, tools, config, context, None)
    }

    fn complete_with_deltas(
        &self,
        messages: &[crate::model::Message],
        tools: &[Value],
        config: &AgentConfig,
        context: &ModelContext<'_>,
        on_delta: &mut dyn FnMut(&str) -> std::io::Result<()>,
    ) -> Result<ModelCompletion, ModelFailure> {
        self.complete_route(messages, tools, config, context, Some(on_delta))
    }

    fn complete(
        &self,
        messages: &[crate::model::Message],
        tools: &[Value],
        config: &AgentConfig,
    ) -> Result<Reply, ModelFailure> {
        let network = NetworkClient::new(config.network.clone()).map_err(network_failure)?;
        let cancellation = CancellationToken::default();
        self.complete_with_context(
            messages,
            tools,
            config,
            &ModelContext {
                network: Some(&network),
                cancellation: &cancellation,
            },
        )
        .map(|completion| completion.reply)
    }
}

pub(crate) fn network_failure(error: NetworkError) -> ModelFailure {
    let kind = match error.kind {
        NetworkErrorKind::Connect
        | NetworkErrorKind::Timeout
        | NetworkErrorKind::Connection
        | NetworkErrorKind::ResponseBody
        | NetworkErrorKind::Proxy => ModelFailureKind::Transient,
        _ => ModelFailureKind::Fatal,
    };
    ModelFailure::new(kind, error.to_string()).with_retries(error.attempts.saturating_sub(1))
}

pub(crate) fn check_http(response: NetworkResponse) -> Result<NetworkResponse, ModelFailure> {
    if response.status.is_success() {
        return Ok(response);
    }
    let body = String::from_utf8_lossy(&response.body);
    Err(http_failure(response.status, &body, response.attempts.saturating_sub(1)))
}

pub(crate) fn collect_http_stream(
    response: NetworkStreamResponse,
) -> Result<NetworkStreamResponse, ModelFailure> {
    if response.status.is_success() {
        return Ok(response);
    }
    let buffered = response.collect().map_err(network_failure)?;
    Err(http_failure(
        buffered.status,
        &String::from_utf8_lossy(&buffered.body),
        buffered.attempts.saturating_sub(1),
    ))
}

pub(crate) fn has_json_content_type(headers: &http::HeaderMap) -> bool {
    headers
        .get(crate::network::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| {
            let mime = value.trim().to_ascii_lowercase();
            mime == "application/json" || mime.ends_with("+json")
        })
}

pub(crate) fn parse_json(text: &str) -> Result<Value, ModelFailure> {
    serde_json::from_str(text)
        .map_err(|_| ModelFailure::new(ModelFailureKind::Fatal, "invalid provider response"))
}

pub(crate) fn response_text(response: NetworkResponse) -> Result<(String, usize), ModelFailure> {
    let retries = response.attempts.saturating_sub(1);
    check_http(response)?;
    let text = String::from_utf8(response.body)
        .map_err(|_| ModelFailure::new(ModelFailureKind::Fatal, "provider response is not UTF-8"))?;
    Ok((text, retries))
}

pub(crate) fn http_failure(status: StatusCode, body: &str, retries: usize) -> ModelFailure {
    let lower = body.to_ascii_lowercase();
    let context_limit = status == StatusCode::BAD_REQUEST
        && [
            "context_length",
            "too many tokens",
            "maximum context",
            "prompt is too long",
            "input is too long",
            "token limit",
        ]
        .iter()
        .any(|needle| lower.contains(needle));
    let kind = if context_limit {
        ModelFailureKind::ContextOverflow
    } else if status == StatusCode::TOO_MANY_REQUESTS {
        ModelFailureKind::RateLimit
    } else if status == StatusCode::REQUEST_TIMEOUT
        || status.as_u16() == 425
        || status.is_server_error()
    {
        ModelFailureKind::Transient
    } else {
        ModelFailureKind::Fatal
    };
    ModelFailure::new(
        kind,
        format!("provider returned HTTP {}", status.as_u16()),
    )
    .with_retries(retries)
}

pub(crate) fn provider_error(error: &Value) -> ModelFailure {
    let code = error
        .get("type")
        .or_else(|| error.get("code"))
        .or_else(|| error.get("status"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let kind = if code.contains("rate_limit") || code.contains("resource_exhausted") {
        ModelFailureKind::RateLimit
    } else if code.contains("overload") || code.contains("unavailable") || code.contains("internal") {
        ModelFailureKind::Transient
    } else if ["context_length", "too many tokens", "maximum context", "prompt is too long"]
        .iter()
        .any(|needle| code.contains(needle) || message.contains(needle))
    {
        ModelFailureKind::ContextOverflow
    } else {
        ModelFailureKind::Fatal
    };
    ModelFailure::new(kind, "provider returned an error event")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Message, ModelFailure, Usage};
    use serde_json::json;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    struct Scripted(Vec<Mutex<VecDeque<Result<Reply, ModelFailure>>>>);

    impl ModelClient for Scripted {
        fn complete(
            &self,
            _: &[Message],
            _: &[Value],
            _: &AgentConfig,
        ) -> Result<Reply, ModelFailure> {
            self.0[0].lock().unwrap().pop_front().unwrap()
        }

        fn complete_with_context(
            &self,
            _: &[Message],
            _: &[Value],
            _: &AgentConfig,
            context: &ModelContext<'_>,
        ) -> Result<ModelCompletion, ModelFailure> {
            let id = context
                .network
                .and_then(|_| None::<usize>)
                .unwrap_or(0);
            let _ = id;
            self.complete(&[], &[], &AgentConfig::default()).map(|reply| ModelCompletion {
                reply,
                retries: 0,
            })
        }
    }

    #[test]
    fn http_failure_maps_retryability_without_echoing_provider_body() {
        let rate = http_failure(StatusCode::TOO_MANY_REQUESTS, "secret detail", 2);
        assert_eq!(rate.kind, ModelFailureKind::RateLimit);
        assert_eq!(rate.retries, 2);
        assert!(!rate.detail.contains("secret"));
        assert_eq!(
            http_failure(StatusCode::BAD_REQUEST, "maximum context exceeded", 0).kind,
            ModelFailureKind::ContextOverflow
        );
        assert_eq!(
            http_failure(StatusCode::UNAUTHORIZED, "private", 0).kind,
            ModelFailureKind::Fatal
        );
    }

    #[test]
    fn provider_error_event_classifies_rate_limit_without_exposing_payload() {
        let error = provider_error(&json!({"type":"rate_limit_error","message":"secret"}));
        assert_eq!(error.kind, ModelFailureKind::RateLimit);
        assert!(!error.detail.contains("secret"));
    }
}

use crate::tool_detail::ToolDetail;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Opaque, provider-owned replay data for this turn, namespaced by protocol
    /// id (see [`crate::providers::protocol::Protocol::metadata_namespace`]).
    ///
    /// Provider codecs read only their own namespace and build request bodies
    /// field by field; this value is never forwarded verbatim to a provider.
    /// Codecs that cannot replay a namespace marked `{"required": true}` for the
    /// target protocol return a redacted error instead of dropping it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<Value>,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self::plain(Role::System, content)
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self::plain(Role::User, content)
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self::plain(Role::Assistant, content)
    }
    pub fn assistant_calls(content: Option<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content,
            tool_calls,
            tool_call_id: None,
            name: None,
            provider_metadata: None,
        }
    }
    pub fn tool(
        call_id: impl Into<String>,
        name: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            role: Role::Tool,
            content: Some(content.into()),
            tool_calls: Vec::new(),
            tool_call_id: Some(call_id.into()),
            name: Some(name.into()),
            provider_metadata: None,
        }
    }
    fn plain(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: Some(content.into()),
            tool_calls: Vec::new(),
            tool_call_id: None,
            name: None,
            provider_metadata: None,
        }
    }
    /// Attach opaque provider replay data; see [`Message::provider_metadata`].
    pub fn with_provider_metadata(mut self, metadata: Value) -> Self {
        self.provider_metadata = Some(metadata);
        self
    }
    /// Provider replay data for one protocol namespace, if present.
    pub fn metadata_for(&self, namespace: &str) -> Option<&Value> {
        self.provider_metadata.as_ref()?.get(namespace)
    }
    /// Text view of the message content (`""` when absent).
    pub fn text(&self) -> &str {
        self.content.as_deref().unwrap_or("")
    }
}

fn default_tool_kind() -> String {
    "function".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type", default = "default_tool_kind")]
    pub kind: String,
    pub function: FunctionCall,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    /// OpenAI-compatible APIs encode function arguments as a JSON string.
    pub arguments: String,
}

impl ToolCall {
    /// The arguments the tool itself should act on.
    ///
    /// The framework's `result_selector` is metadata about the result view the model
    /// wants, not an argument of the tool, so it is removed here before any tool code
    /// validates or runs the call. The raw wire string is kept untouched for replay.
    pub fn parsed_arguments(&self) -> Result<Value, String> {
        let raw = self.function.arguments.trim();
        if raw.is_empty() {
            return Ok(Value::Object(serde_json::Map::new()));
        }
        let value: Value =
            serde_json::from_str(raw).map_err(|e| format!("invalid JSON arguments: {e}"))?;
        Ok(crate::result_selector::without_result_selector(&value))
    }

    /// The `result_selector` the model attached to this call, when it sent one.
    pub fn result_selector(&self) -> Option<Value> {
        let raw = self.function.arguments.trim();
        if raw.is_empty() {
            return None;
        }
        let value: Value = serde_json::from_str(raw).ok()?;
        value
            .get(crate::result_selector::RESULT_SELECTOR_KEY)
            .cloned()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Total input tokens, including both cache reads and cache writes.
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    /// Input tokens served from the provider's prefix cache. This is a subset of
    /// [`Usage::prompt_tokens`], not an additional amount.
    #[serde(default)]
    pub cached_tokens: usize,
    /// Input tokens written to the provider's prefix cache. Anthropic reports this
    /// separately and it is already included in [`Usage::prompt_tokens`]; protocols
    /// with automatic caching leave it at zero.
    #[serde(default)]
    pub cache_write_tokens: usize,
}

impl Usage {
    pub fn total(self) -> usize {
        self.prompt_tokens.saturating_add(self.completion_tokens)
    }
    /// Sum two accounting snapshots. Every field is additive; `cached_tokens`
    /// stays a subset of the summed `prompt_tokens`.
    pub fn plus(self, other: Self) -> Self {
        Self {
            prompt_tokens: self.prompt_tokens.saturating_add(other.prompt_tokens),
            completion_tokens: self
                .completion_tokens
                .saturating_add(other.completion_tokens),
            cached_tokens: self.cached_tokens.saturating_add(other.cached_tokens),
            cache_write_tokens: self
                .cache_write_tokens
                .saturating_add(other.cache_write_tokens),
        }
    }
    /// Input tokens that were neither cache reads nor cache writes.
    pub fn uncached_tokens(self) -> usize {
        self.prompt_tokens
            .saturating_sub(self.cached_tokens)
            .saturating_sub(self.cache_write_tokens)
    }
}

/// One increment of a streaming model reply.
///
/// Native provider adapters emit these as bytes arrive. The terminal [`Reply`]
/// remains authoritative: a sink that renders events must never execute tools
/// from [`ModelEvent::ToolCallDelta`] alone, because deltas may be truncated,
/// superseded, or belong to a refusal that produces no tool call at all.
#[derive(Clone, Debug, PartialEq)]
pub enum ModelEvent {
    /// Append this text to the assistant content.
    TextDelta(String),
    /// One fragment of a tool call. `index` is the provider's stable slot for the
    /// call within this reply; `id` and `name` are present once known.
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments: String,
    },
    /// Token accounting, emitted when the provider reports it.
    Usage(Usage),
}

#[derive(Clone, Debug)]
pub struct Reply {
    pub message: Message,
    pub usage: Usage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelFailureKind {
    Transient,
    RateLimit,
    Fatal,
    ContextOverflow,
}

#[derive(Clone, Debug)]
pub struct ModelFailure {
    pub kind: ModelFailureKind,
    pub detail: String,
    /// Network-policy retries already spent by this logical call.
    pub retries: usize,
}

impl ModelFailure {
    pub fn new(kind: ModelFailureKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
            retries: 0,
        }
    }

    pub fn with_retries(mut self, retries: usize) -> Self {
        self.retries = retries;
        self
    }

    /// The host's text sink failed (for example a closed stdout).
    ///
    /// Fatal and never retried: text may already have been painted, and the sink
    /// error itself is not echoed because it can carry host-side path detail.
    pub fn delta_sink() -> Self {
        Self::new(ModelFailureKind::Fatal, "model text sink failed")
    }
}

/// Stable identity of the outgoing prompt prefix for provider cache pinning.
///
/// `key` names the conversation. `epoch` changes only when the prefix *shape*
/// changes: the system prompt, the installed compaction summary, the first
/// retained history position, or the tool schemas. Appending to the transcript
/// must not change it, because an unchanged prefix is what keeps a provider's
/// prefix cache warm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheHint<'a> {
    pub key: &'a str,
    pub epoch: u64,
}

/// Host-owned network and cancellation state for one model operation.
pub struct ModelContext<'a> {
    /// None for offline/scripted adapters; network-managed adapters receive Some.
    pub network: Option<&'a crate::network::NetworkClient>,
    pub cancellation: &'a crate::tool::CancellationToken,
    /// Present when the adapter may pin a provider credential to this prefix.
    /// The hint is advisory: adapters without a routing layer ignore it.
    pub cache: Option<CacheHint<'a>>,
}

pub struct ModelCompletion {
    pub reply: Reply,
    pub retries: usize,
    /// Upstream model identifier that produced this reply, when the adapter knows it.
    ///
    /// Compaction resolves its per-model threshold from this name. An adapter that
    /// speaks only one configured model may leave it `None`; the loop then falls back to
    /// the route name in [`crate::AgentConfig::model`].
    pub model: Option<String>,
    /// Detail policy of the provider that served this reply.
    ///
    /// The loop applies it to the live tool take and records the tool results with its
    /// usual complete transcript; the router separately reduces the next outgoing
    /// request for whichever provider ends up serving it.
    pub tool_detail: ToolDetail,
}

impl ModelCompletion {
    pub fn new(reply: Reply, retries: usize) -> Self {
        Self {
            reply,
            retries,
            model: None,
            tool_detail: ToolDetail::Full,
        }
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    pub fn with_tool_detail(mut self, tool_detail: ToolDetail) -> Self {
        self.tool_detail = tool_detail;
        self
    }
}

pub trait ModelClient: Send + Sync {
    /// Explicitly configured routes a child may select. An empty list disables
    /// overrides even when the host's model-selection feature flag is enabled.
    fn available_routes(&self) -> Vec<String> {
        Vec::new()
    }

    /// True for adapters which delegate retry/replay decisions to NetworkClient.
    /// AgentLoop must not multiply their attempt budget with its legacy loop.
    fn manages_network_retries(&self) -> bool {
        false
    }

    fn complete_with_context(
        &self,
        messages: &[Message],
        tools: &[Value],
        config: &crate::config::AgentConfig,
        _context: &ModelContext<'_>,
    ) -> Result<ModelCompletion, ModelFailure> {
        self.complete(messages, tools, config)
            .map(|reply| ModelCompletion::new(reply, 0))
    }

    /// Streaming variant of [`ModelClient::complete_with_context`].
    ///
    /// `on_delta` receives model *text* while the turn is still open, so a host's
    /// foreground loop can paint it before anything is committed. Deltas are
    /// display only: the assistant message and its tool calls become history
    /// solely through the returned [`ModelCompletion`], so an interrupted or
    /// malformed stream leaves no partial turn behind.
    ///
    /// Adapters that speak no streaming protocol need no change: this provided
    /// method runs the buffered call and hands the whole text to the sink once,
    /// after the reply has already been validated. That keeps every existing
    /// [`ModelClient`] implementor source-compatible.
    fn complete_with_deltas(
        &self,
        messages: &[Message],
        tools: &[Value],
        config: &crate::config::AgentConfig,
        context: &ModelContext<'_>,
        on_delta: &mut dyn FnMut(&str) -> std::io::Result<()>,
    ) -> Result<ModelCompletion, ModelFailure> {
        let completion = self.complete_with_context(messages, tools, config, context)?;
        if let Some(text) = completion.reply.message.content.as_deref() {
            if !text.is_empty() {
                on_delta(text).map_err(|_| ModelFailure::delta_sink())?;
            }
        }
        Ok(completion)
    }

    fn complete(
        &self,
        messages: &[Message],
        tools: &[Value],
        config: &crate::config::AgentConfig,
    ) -> Result<Reply, ModelFailure>;
}

#[cfg(test)]
mod tests {
    use super::{FunctionCall, ToolCall, Usage};

    #[test]
    fn cache_accounting_stays_a_subset_when_summed() {
        let first = Usage {
            prompt_tokens: 100,
            completion_tokens: 4,
            cached_tokens: 60,
            cache_write_tokens: 10,
        };
        let second = Usage {
            prompt_tokens: 50,
            completion_tokens: 2,
            cached_tokens: 20,
            cache_write_tokens: 5,
        };
        let sum = first.plus(second);
        assert_eq!(sum.prompt_tokens, 150);
        assert_eq!(sum.cached_tokens, 80);
        assert_eq!(sum.cache_write_tokens, 15);
        assert_eq!(sum.uncached_tokens(), 55);
    }

    #[test]
    fn uncached_accounting_never_underflows_on_inconsistent_reports() {
        let usage = Usage {
            prompt_tokens: 10,
            completion_tokens: 1,
            cached_tokens: 12,
            cache_write_tokens: 3,
        };
        assert_eq!(usage.uncached_tokens(), 0);
    }

    fn call(arguments: &str) -> ToolCall {
        ToolCall {
            id: "call-1".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "echo".into(),
                arguments: arguments.into(),
            },
        }
    }

    #[test]
    fn the_result_selector_is_kept_on_the_wire_but_not_in_the_tool_arguments() {
        let raw = r#"{"text":"hello","result_selector":{"mode":"line_range","start_line":1,"end_line":1}}"#;
        let tool_call = call(raw);
        assert_eq!(
            tool_call.function.arguments, raw,
            "replay keeps the exact wire form"
        );
        assert_eq!(
            tool_call.parsed_arguments().unwrap(),
            serde_json::json!({"text":"hello"})
        );
        assert_eq!(
            tool_call.result_selector().unwrap(),
            serde_json::json!({"mode":"line_range","start_line":1,"end_line":1})
        );
        assert_eq!(call(r#"{"text":"hello"}"#).result_selector(), None);
        assert!(call("{not json").parsed_arguments().is_err());
        assert_eq!(call("").result_selector(), None);
    }
}

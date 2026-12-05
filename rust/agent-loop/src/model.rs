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
    pub fn parsed_arguments(&self) -> Result<Value, String> {
        let raw = self.function.arguments.trim();
        if raw.is_empty() {
            return Ok(Value::Object(serde_json::Map::new()));
        }
        serde_json::from_str(raw).map_err(|e| format!("invalid JSON arguments: {e}"))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
}

impl Usage {
    pub fn total(self) -> usize {
        self.prompt_tokens.saturating_add(self.completion_tokens)
    }
    pub fn plus(self, other: Self) -> Self {
        Self {
            prompt_tokens: self.prompt_tokens.saturating_add(other.prompt_tokens),
            completion_tokens: self
                .completion_tokens
                .saturating_add(other.completion_tokens),
        }
    }
}

/// One increment of a streaming model reply.
///
/// Adapters that stream natively emit these as bytes arrive. The terminal
/// [`Reply`] remains authoritative: a sink that renders events must never
/// execute tools from [`ModelEvent::ToolCallDelta`] alone, because deltas may be
/// truncated, superseded, or belong to a refusal that produces no tool call at
/// all.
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
}

/// Host-owned network and cancellation state for one model operation.
pub struct ModelContext<'a> {
    /// None for offline/scripted adapters; network-managed adapters receive Some.
    pub network: Option<&'a crate::network::NetworkClient>,
    pub cancellation: &'a crate::tool::CancellationToken,
}

pub struct ModelCompletion {
    pub reply: Reply,
    pub retries: usize,
}

pub trait ModelClient: Send + Sync {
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
            .map(|reply| ModelCompletion { reply, retries: 0 })
    }

    /// Streaming entry point.
    ///
    /// Native adapters override this and emit [`ModelEvent`]s as the provider
    /// streams. The default implementation is a complete-once fallback for
    /// legacy adapters: it delegates to [`ModelClient::complete_with_context`]
    /// and then replays the finished reply through the sink exactly once, so a
    /// host can use one code path for both kinds of adapter.
    fn complete_streaming_with_context(
        &self,
        messages: &[Message],
        tools: &[Value],
        config: &crate::config::AgentConfig,
        context: &ModelContext<'_>,
        sink: &mut dyn FnMut(ModelEvent),
    ) -> Result<ModelCompletion, ModelFailure> {
        let completion = self.complete_with_context(messages, tools, config, context)?;
        let reply = &completion.reply;
        if let Some(text) = reply.message.content.as_deref() {
            if !text.is_empty() {
                sink(ModelEvent::TextDelta(text.to_string()));
            }
        }
        for (index, call) in reply.message.tool_calls.iter().enumerate() {
            sink(ModelEvent::ToolCallDelta {
                index,
                id: Some(call.id.clone()),
                name: Some(call.function.name.clone()),
                arguments: call.function.arguments.clone(),
            });
        }
        sink(ModelEvent::Usage(reply.usage));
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
    use super::*;
    use crate::config::AgentConfig;

    struct LegacyModel {
        reply: Reply,
    }

    impl ModelClient for LegacyModel {
        fn complete(
            &self,
            _messages: &[Message],
            _tools: &[Value],
            _config: &AgentConfig,
        ) -> Result<Reply, ModelFailure> {
            Ok(self.reply.clone())
        }
    }

    fn reply() -> Reply {
        Reply {
            message: Message::assistant_calls(
                Some("hello".into()),
                vec![ToolCall {
                    id: "c1".into(),
                    kind: "function".into(),
                    function: FunctionCall {
                        name: "echo".into(),
                        arguments: "{\"text\":\"hi\"}".into(),
                    },
                }],
            ),
            usage: Usage {
                prompt_tokens: 3,
                completion_tokens: 4,
            },
        }
    }

    #[test]
    fn default_streaming_emits_the_finished_reply_once() {
        let model = LegacyModel { reply: reply() };
        let config = AgentConfig::default();
        let cancellation = crate::tool::CancellationToken::default();
        let context = ModelContext {
            network: None,
            cancellation: &cancellation,
        };
        let mut events = Vec::new();
        let completion = model
            .complete_streaming_with_context(
                &[Message::user("hi")],
                &[],
                &config,
                &context,
                &mut |event| events.push(event),
            )
            .unwrap();
        assert_eq!(completion.reply.message.content.as_deref(), Some("hello"));
        assert_eq!(
            events,
            vec![
                ModelEvent::TextDelta("hello".into()),
                ModelEvent::ToolCallDelta {
                    index: 0,
                    id: Some("c1".into()),
                    name: Some("echo".into()),
                    arguments: "{\"text\":\"hi\"}".into(),
                },
                ModelEvent::Usage(Usage {
                    prompt_tokens: 3,
                    completion_tokens: 4,
                }),
            ]
        );
    }

    #[test]
    fn provider_metadata_is_optional_and_round_trips() {
        let message = Message::user("hi")
            .with_provider_metadata(serde_json::json!({"anthropic": {"required": false}}));
        assert!(message.metadata_for("anthropic").is_some());
        assert!(message.metadata_for("gemini").is_none());
        let encoded = serde_json::to_value(&message).unwrap();
        assert_eq!(encoded["provider_metadata"]["anthropic"]["required"], false);
        let plain = serde_json::to_value(Message::user("hi")).unwrap();
        assert!(plain.get("provider_metadata").is_none());
        let decoded: Message = serde_json::from_value(plain).unwrap();
        assert!(decoded.provider_metadata.is_none());
    }
}

use crate::config::AgentConfig;
use crate::model::{
    FunctionCall, Message, ModelClient, ModelCompletion, ModelContext, ModelFailure,
    ModelFailureKind, Reply, Role, ToolCall, Usage,
};
use crate::network::{Method, NetworkClient, NetworkError, NetworkErrorKind, NetworkRequest};
use crate::tool::CancellationToken;
use serde_json::{json, Value};
use std::time::Duration;

pub struct OpenAiCompatibleClient {
    endpoint: String,
    api_key: Option<String>,
    model: Option<String>,
    timeout: Duration,
    module_id: String,
    server_idempotency: bool,
}

impl OpenAiCompatibleClient {
    pub fn new(
        base_url: &str,
        api_key: Option<String>,
        model: Option<String>,
        timeout: Duration,
    ) -> Result<Self, String> {
        if timeout.is_zero() {
            return Err("model timeout must be nonzero".into());
        }
        let mut url = NetworkRequest::new(Method::POST, base_url)
            .map_err(|e| e.to_string())?
            .url;
        let base = url.path().trim_end_matches('/');
        let path = if base.ends_with("/chat/completions") {
            base.to_string()
        } else {
            format!("{base}/chat/completions")
        };
        url.set_path(&path);
        Ok(Self {
            endpoint: url.into(),
            api_key,
            model,
            timeout,
            module_id: "model".into(),
            server_idempotency: false,
        })
    }

    /// Select a host-registered agent-class policy (including its own proxy).
    pub fn with_module(mut self, module_id: impl Into<String>) -> Self {
        self.module_id = module_id.into();
        self
    }

    /// Opt in only when this provider documents server-side Idempotency-Key
    /// deduplication. Each logical completion gets a fresh random key, retained
    /// across its network retries. OpenAI compatibility alone is not sufficient.
    pub fn with_server_idempotency(mut self, supported: bool) -> Self {
        self.server_idempotency = supported;
        self
    }
}

impl ModelClient for OpenAiCompatibleClient {
    fn manages_network_retries(&self) -> bool {
        true
    }

    fn complete_with_context(
        &self,
        messages: &[Message],
        tools: &[Value],
        config: &AgentConfig,
        context: &ModelContext<'_>,
    ) -> Result<ModelCompletion, ModelFailure> {
        let module = context
            .network
            .ok_or_else(|| {
                ModelFailure::new(ModelFailureKind::Fatal, "model network context is missing")
            })?
            .agent_module(&self.module_id)
            .map_err(model_network_failure)?;
        let model = self.model.as_deref().unwrap_or(&config.model);
        let messages: Vec<Message> = messages
            .iter()
            .map(|message| {
                crate::providers::codecs::require_replayable_metadata(
                    message,
                    crate::providers::Protocol::OpenaiChat,
                )?;
                let mut wire = message.clone();
                wire.provider_metadata = None;
                Ok(wire)
            })
            .collect::<Result<_, ModelFailure>>()?;
        let mut body = json!({"model": model, "messages": messages, "stream": false});
        if !tools.is_empty() {
            body["tools"] = json!(tools);
            body["tool_choice"] = json!("auto");
        }
        let mut request = NetworkRequest::new(Method::POST, &self.endpoint)
            .and_then(|request| request.json(&body))
            .map_err(model_network_failure)?;
        request.timeout = Some(self.timeout);
        if let Some(key) = &self.api_key {
            request = request
                .header("authorization", &format!("Bearer {key}"))
                .map_err(model_network_failure)?;
        }
        if self.server_idempotency {
            // This is a uniqueness token, not an authentication secret.
            request = request
                .with_idempotency_key(&format!("lll-model-{:032x}", fastrand::u128(..)))
                .map_err(model_network_failure)?;
        }
        let response = module
            .execute(request, context.cancellation)
            .map_err(model_network_failure)?;
        let retries = response.attempts.saturating_sub(1);
        if !response.status.is_success() {
            let text = String::from_utf8_lossy(&response.body);
            let kind = if response.status.as_u16() == 400 && looks_like_context_overflow(&text) {
                ModelFailureKind::ContextOverflow
            } else if response.status.as_u16() == 429 {
                ModelFailureKind::RateLimit
            } else if response.status.is_client_error() {
                ModelFailureKind::Fatal
            } else {
                ModelFailureKind::Transient
            };
            // Error bodies can echo input or credentials. Use them for local
            // classification only, never copy them into model/inbox/log errors.
            return Err(ModelFailure::new(
                kind,
                format!("model HTTP request returned {}", response.status.as_u16()),
            )
            .with_retries(retries));
        }
        let text = response.text().map_err(model_network_failure)?;
        let reply = parse_reply(text).map_err(|_| {
            ModelFailure::new(ModelFailureKind::Fatal, "invalid model response")
                .with_retries(retries)
        })?;
        Ok(ModelCompletion { reply, retries })
    }

    fn complete(
        &self,
        messages: &[Message],
        tools: &[Value],
        config: &AgentConfig,
    ) -> Result<Reply, ModelFailure> {
        let network = NetworkClient::new(config.network.clone()).map_err(model_network_failure)?;
        self.complete_with_context(
            messages,
            tools,
            config,
            &ModelContext {
                network: Some(&network),
                cancellation: &CancellationToken::default(),
            },
        )
        .map(|completion| completion.reply)
    }
}

fn model_network_failure(error: NetworkError) -> ModelFailure {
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

pub fn parse_reply(text: &str) -> Result<Reply, String> {
    let root: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let choices = root
        .get("choices")
        .and_then(Value::as_array)
        .ok_or("response has no choices array")?;
    let message = choices
        .first()
        .and_then(|choice| choice.get("message"))
        .ok_or("response has no choice message")?;
    let content = match message.get("content") {
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Null) | None => None,
        Some(value) => Some(value.to_string()),
    };
    let mut calls = Vec::new();
    if let Some(items) = message.get("tool_calls").and_then(Value::as_array) {
        for item in items {
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("call_unknown")
                .to_string();
            let function = item.get("function").ok_or("tool call has no function")?;
            let name = function
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let arguments = match function.get("arguments") {
                Some(Value::String(raw)) => raw.clone(),
                Some(value) => serde_json::to_string(value).map_err(|error| error.to_string())?,
                None => "{}".into(),
            };
            calls.push(ToolCall {
                id,
                kind: "function".into(),
                function: FunctionCall { name, arguments },
            });
        }
    }
    let usage = root
        .get("usage")
        .map_or_else(Usage::default, |usage| Usage {
            prompt_tokens: usage
                .get("prompt_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
            completion_tokens: usage
                .get("completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
        });
    Ok(Reply {
        message: Message {
            role: Role::Assistant,
            content,
            tool_calls: calls,
            tool_call_id: None,
            name: None,
            provider_metadata: None,
        },
        usage,
    })
}

pub fn parse_sse(text: &str) -> Result<Reply, String> {
    let mut content = String::new();
    let mut tool_calls: std::collections::BTreeMap<usize, (String, String, String)> =
        std::collections::BTreeMap::new();
    let mut usage = Usage::default();
    let mut saw_data = false;
    for line in text.lines() {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() {
            continue;
        }
        saw_data = true;
        if data == "[DONE]" {
            break;
        }
        let chunk: Value = match serde_json::from_str(data) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if let Some(value) = chunk.get("usage") {
            usage.prompt_tokens = value
                .get("prompt_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(usage.prompt_tokens as u64) as usize;
            usage.completion_tokens = value
                .get("completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(usage.completion_tokens as u64)
                as usize;
        }
        let Some(delta) = chunk.pointer("/choices/0/delta") else {
            continue;
        };
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            content.push_str(text);
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let index = call
                    .get("index")
                    .and_then(Value::as_u64)
                    .unwrap_or(tool_calls.len() as u64) as usize;
                let entry = tool_calls
                    .entry(index)
                    .or_insert_with(|| (format!("call_{index}"), String::new(), String::new()));
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    entry.0 = id.to_string();
                }
                if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) {
                    entry.1.push_str(name);
                }
                if let Some(args) = call.pointer("/function/arguments") {
                    if let Some(args) = args.as_str() {
                        entry.2.push_str(args);
                    } else {
                        entry.2.push_str(&args.to_string());
                    }
                }
            }
        }
    }
    if !saw_data {
        return parse_reply(text);
    }
    let calls = tool_calls
        .into_iter()
        .map(|(_, (id, name, arguments))| ToolCall {
            id,
            kind: "function".into(),
            function: FunctionCall {
                name: if name.is_empty() {
                    "unknown".into()
                } else {
                    name
                },
                arguments,
            },
        })
        .collect();
    Ok(Reply {
        message: Message {
            role: Role::Assistant,
            content: Some(content),
            tool_calls: calls,
            tool_call_id: None,
            name: None,
            provider_metadata: None,
        },
        usage,
    })
}
fn looks_like_context_overflow(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("context_length")
        || text.contains("too many tokens")
        || text.contains("maximum context")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_completion_with_tool_call_and_usage() {
        let reply = parse_reply(r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"echo","arguments":"{\"text\":\"hi\"}"}}]}}],"usage":{"prompt_tokens":7,"completion_tokens":3}}"#).unwrap();
        assert_eq!(reply.message.tool_calls[0].function.name, "echo");
        assert_eq!(
            reply.message.tool_calls[0].parsed_arguments().unwrap()["text"],
            "hi"
        );
        assert_eq!(reply.usage.total(), 10);
    }
    #[test]
    fn parses_sse_tool_arguments_fragmented_by_index() {
        let sse = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"ec\",\"arguments\":\"{\\\"x\\\":\"}}]}}]}\n\ndata: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"ho\",\"arguments\":\"1}\"}}]}}]}\n\ndata: [DONE]\n";
        let reply = parse_sse(sse).unwrap();
        assert_eq!(reply.message.tool_calls[0].function.name, "echo");
        assert_eq!(
            reply.message.tool_calls[0].parsed_arguments().unwrap()["x"],
            1
        );
    }
}

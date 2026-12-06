mod sse;

use crate::config::AgentConfig;
use crate::model::{
    FunctionCall, Message, ModelClient, ModelCompletion, ModelContext, ModelFailure,
    ModelFailureKind, Reply, Role, ToolCall, Usage,
};
use crate::network::{
    header, Method, NetworkClient, NetworkError, NetworkErrorKind, NetworkRequest, NetworkResponse,
    NetworkStreamResponse, StatusCode,
};
use crate::tool::CancellationToken;
use serde::Serialize;
use serde_json::Value;
use std::borrow::Cow;
use std::time::Duration;

pub struct OpenAiCompatibleClient {
    endpoint: String,
    api_key: Option<String>,
    model: Option<String>,
    timeout: Duration,
    module_id: String,
    server_idempotency: bool,
    streaming_request: bool,
    streaming_response: bool,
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
            streaming_request: false,
            streaming_response: false,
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

    /// Encode the JSON request body incrementally using HTTP chunked framing.
    pub fn with_streaming_request(mut self, enabled: bool) -> Self {
        self.streaming_request = enabled;
        self
    }

    /// Request a streamed OpenAI-compatible Chat Completions response.
    pub fn with_streaming_response(mut self, enabled: bool) -> Self {
        self.streaming_response = enabled;
        self
    }

    fn perform(
        &self,
        messages: &[Message],
        tools: &[Value],
        config: &AgentConfig,
        context: &ModelContext<'_>,
        sink: &mut DeltaSink<'_>,
    ) -> Result<ModelCompletion, ModelFailure> {
        let module = context
            .network
            .ok_or_else(|| {
                ModelFailure::new(ModelFailureKind::Fatal, "model network context is missing")
            })?
            .agent_module(&self.module_id)
            .map_err(model_network_failure)?;
        let model = self.model.as_deref().unwrap_or(&config.model);
        // This adapter speaks only the plain OpenAI Chat wire format: it cannot
        // replay another protocol's opaque state, and it must not forward it as
        // an unknown JSON field either. Optional metadata is dropped; required
        // metadata fails closed instead of silently invalidating the next turn.
        let messages = sanitize_messages(messages)?;
        let body = ChatRequest {
            model: Cow::Borrowed(model),
            messages: Cow::Owned(messages),
            stream: self.streaming_response,
            tools: (!tools.is_empty()).then_some(Cow::Borrowed(tools)),
            tool_choice: (!tools.is_empty()).then_some("auto"),
        };
        let mut request = NetworkRequest::new(Method::POST, &self.endpoint)
            .and_then(|request| {
                if self.streaming_request {
                    request.json_stream(body.into_owned())
                } else {
                    request.json(&body)
                }
            })
            .map_err(model_network_failure)?;
        if self.streaming_response {
            request = request
                .header("accept", "text/event-stream, application/json")
                .map_err(model_network_failure)?;
        }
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
        if self.streaming_response {
            let response = module
                .open_stream(request, context.cancellation)
                .map_err(model_network_failure)?;
            return read_streaming_reply(response, sink);
        }
        let response = module
            .execute(request, context.cancellation)
            .map_err(model_network_failure)?;
        read_buffered_reply(response, sink)
    }
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: Cow<'a, str>,
    messages: Cow<'a, [Message]>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Cow<'a, [Value]>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<&'static str>,
}

impl ChatRequest<'_> {
    fn into_owned(self) -> ChatRequest<'static> {
        ChatRequest {
            model: Cow::Owned(self.model.into_owned()),
            messages: Cow::Owned(self.messages.into_owned()),
            stream: self.stream,
            tools: self.tools.map(|tools| Cow::Owned(tools.into_owned())),
            tool_choice: self.tool_choice,
        }
    }
}

type DeltaSink<'a> = dyn FnMut(&str) -> std::io::Result<()> + 'a;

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
        self.perform(messages, tools, config, context, &mut |_| Ok(()))
    }

    fn complete_with_deltas(
        &self,
        messages: &[Message],
        tools: &[Value],
        config: &AgentConfig,
        context: &ModelContext<'_>,
        on_delta: &mut DeltaSink<'_>,
    ) -> Result<ModelCompletion, ModelFailure> {
        self.perform(messages, tools, config, context, on_delta)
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
                cache: None,
            },
        )
        .map(|completion| completion.reply)
    }
}

fn read_streaming_reply(
    mut response: NetworkStreamResponse,
    sink: &mut DeltaSink<'_>,
) -> Result<ModelCompletion, ModelFailure> {
    if !response.status.is_success() || has_json_content_type(&response) {
        return read_buffered_reply(response.collect().map_err(model_network_failure)?, sink);
    }
    let retries = response.attempts.saturating_sub(1);
    let mut decoder = sse::Decoder::default();
    let mut started = false;
    while let Some(chunk) = response.next_chunk().map_err(model_network_failure)? {
        if !started {
            let first = chunk.iter().find(|byte| !byte.is_ascii_whitespace());
            if first == Some(&b'{') {
                // Some compatible servers return JSON without a Content-Type.
                // Consume the same response so the POST is still sent once.
                let mut response = response.collect().map_err(model_network_failure)?;
                let mut body = chunk.to_vec();
                body.append(&mut response.body);
                response.body = body;
                return read_buffered_reply(response, sink);
            }
            started = first.is_some();
        }
        if decoder
            .push(&chunk, sink)
            .map_err(|error| stream_failure(error, retries))?
        {
            break;
        }
    }
    let reply = decoder
        .finish(sink)
        .map_err(|error| stream_failure(error, retries))?;
    Ok(ModelCompletion::new(reply, retries))
}

fn has_json_content_type(response: &NetworkStreamResponse) -> bool {
    response
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| {
            let mime = value.trim().to_ascii_lowercase();
            mime == "application/json" || mime.ends_with("+json")
        })
}

fn read_buffered_reply(
    response: NetworkResponse,
    sink: &mut DeltaSink<'_>,
) -> Result<ModelCompletion, ModelFailure> {
    let retries = response.attempts.saturating_sub(1);
    if !response.status.is_success() {
        return Err(http_failure(response.status, &response.body, retries));
    }
    let text = response.text().map_err(model_network_failure)?;
    let reply = parse_reply(text).map_err(|_| {
        ModelFailure::new(ModelFailureKind::Fatal, "invalid model response").with_retries(retries)
    })?;
    if let Some(text) = reply
        .message
        .content
        .as_deref()
        .filter(|text| !text.is_empty())
    {
        sink(text).map_err(|_| ModelFailure::delta_sink().with_retries(retries))?;
    }
    Ok(ModelCompletion::new(reply, retries))
}

fn http_failure(status: StatusCode, body: &[u8], retries: usize) -> ModelFailure {
    let kind = if status == StatusCode::BAD_REQUEST
        && looks_like_context_overflow(&String::from_utf8_lossy(body))
    {
        ModelFailureKind::ContextOverflow
    } else if status == StatusCode::TOO_MANY_REQUESTS {
        ModelFailureKind::RateLimit
    } else if status.is_client_error() {
        ModelFailureKind::Fatal
    } else {
        ModelFailureKind::Transient
    };
    ModelFailure::new(
        kind,
        format!("model HTTP request returned {}", status.as_u16()),
    )
    .with_retries(retries)
}

fn stream_failure(error: sse::StreamError, retries: usize) -> ModelFailure {
    let kind = match error {
        sse::StreamError::ContextOverflow => ModelFailureKind::ContextOverflow,
        sse::StreamError::Interrupted => ModelFailureKind::Transient,
        _ => ModelFailureKind::Fatal,
    };
    ModelFailure::new(kind, error.message()).with_retries(retries)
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

/// Strip provider replay data that this wire format cannot carry.
///
/// A namespace marked `required` means dropping it would make the next provider
/// request invalid, so the adapter refuses rather than sending a broken turn.
fn sanitize_messages(messages: &[Message]) -> Result<Vec<Message>, ModelFailure> {
    messages
        .iter()
        .map(|message| {
            let required = message
                .provider_metadata
                .as_ref()
                .and_then(Value::as_object)
                .is_some_and(|namespaces| {
                    namespaces
                        .values()
                        .any(|value| value.get("required").and_then(Value::as_bool) == Some(true))
                });
            if required {
                return Err(ModelFailure::new(
                    ModelFailureKind::Fatal,
                    "message carries provider metadata that this adapter cannot replay",
                ));
            }
            let mut message = message.clone();
            message.provider_metadata = None;
            Ok(message)
        })
        .collect()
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
            cached_tokens: usage
                .pointer("/prompt_tokens_details/cached_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
            ..Usage::default()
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
    if text.trim_start().starts_with('{') {
        return parse_reply(text);
    }
    let mut decoder = sse::Decoder::default();
    let mut sink = |_: &str| Ok(());
    decoder
        .push(text.as_bytes(), &mut sink)
        .map_err(|error| error.message().to_owned())?;
    decoder
        .finish(&mut sink)
        .map_err(|error| error.message().to_owned())
}

fn provider_context_overflow(error: &Value) -> bool {
    let error = error.get("error").unwrap_or(error);
    ["code", "type", "message"].into_iter().any(|field| {
        error
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(looks_like_context_overflow)
    }) || error.as_str().is_some_and(looks_like_context_overflow)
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

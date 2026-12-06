//! Native provider codecs: request builders, response parsers, stream decoders.
//!
//! Everything here is I/O free. [`build_request`] returns a
//! [`NetworkRequest`] description that the host's network module executes, and
//! [`parse_response`] / [`StreamDecoder`] decode bytes the transport already
//! delivered. No codec opens a socket, creates a client, reads the clock, or
//! retries anything; retry and cancellation policy stay with the transport and
//! the agent loop.
//!
//! # Supported subset
//!
//! | protocol           | request body                     | reply content                     | streaming                  |
//! |--------------------|----------------------------------|-----------------------------------|----------------------------|
//! | `openai_chat`      | `model`, `messages`, `tools`, `max_tokens`, `stream` | text, `tool_calls`, `usage` | SSE, `data: [DONE]` terminal |
//! | `openai_responses` | `model`, `input` items, `tools`, `max_output_tokens` | text, `function_call`, `usage`, replayable `reasoning` items | SSE, `response.completed` terminal |
//! | `anthropic`        | `model`, `system`, `messages` blocks, `tools`, `max_tokens` | text, `tool_use`, thinking/redacted thinking, `usage` | SSE, `message_stop` terminal |
//! | `gemini`           | `contents` parts, `systemInstruction`, `functionDeclarations`, `generationConfig` | text, `functionCall`, `thoughtSignature`, usage | SSE via `alt=sse`, terminal `finishReason` |
//!
//! Deliberately out of scope: multimodal/audio content, `n > 1`, logprobs,
//! provider-hosted (server-side) tools, Anthropic prompt caching markers, and
//! Gemini interaction APIs. Anything outside the subset is either rejected with a
//! redacted error or ignored deterministically — never guessed.
//!
//! # Provider metadata
//!
//! Some protocols require opaque values from the previous turn to be replayed
//! verbatim (Anthropic thinking signatures, Gemini thought signatures, OpenAI
//! `reasoning` items with encrypted content). Those live in
//! [`Message::provider_metadata`](crate::model::Message::provider_metadata),
//! namespaced per protocol. Each codec reads only its own namespace, emits
//! `{"required": true}` only when dropping the value would make the next request
//! invalid, and refuses to translate a *required* foreign namespace. Optional
//! foreign metadata is ignored, so mixed-provider plaintext histories keep
//! working.

pub mod anthropic;
pub mod gemini;
pub mod openai_chat;
pub mod openai_responses;

#[cfg(test)]
mod regression_tests;

use crate::model::{
    FunctionCall, Message, ModelEvent, ModelFailure, ModelFailureKind, Reply, ToolCall, Usage,
};
use crate::network::{Method, NetworkError, NetworkErrorKind, NetworkRequest};
use crate::providers::protocol::Protocol;
use serde_json::{json, Value};
use std::collections::BTreeMap;

mod sse;

pub use sse::{Frame, Framer, MAX_EVENT_BYTES};

/// Everything a codec needs to describe one provider request.
///
/// `base_url` is an API root, never a full endpoint; see
/// [`Protocol::endpoint`](crate::providers::protocol::Protocol::endpoint).
pub struct RequestOptions<'a> {
    /// Wire protocol to encode.
    pub protocol: Protocol,
    /// API root, e.g. `https://api.openai.com/v1`.
    pub base_url: &'a str,
    /// Credential for the protocol's own auth header. `None` sends no credential
    /// (for example when a proxy already injects one).
    pub api_key: Option<&'a str>,
    /// Provider model identifier.
    pub model: &'a str,
    /// Requested output ceiling. `0` means "omit the field and use the provider
    /// default"; Anthropic falls back to [`anthropic::DEFAULT_MAX_TOKENS`].
    pub max_tokens: u32,
    /// Protocol version override. Anthropic: `anthropic-version` header. Gemini:
    /// replaces a trailing version path segment. OpenAI: ignored.
    pub api_version: Option<&'a str>,
    /// Extra caller headers. Reserved names are rejected; protocol auth headers
    /// always win over caller-supplied values.
    pub headers: &'a std::collections::BTreeMap<String, String>,
    /// Ask for incremental delivery; the caller must then drive
    /// [`StreamDecoder`] instead of [`parse_response`].
    pub stream: bool,
}

impl std::fmt::Debug for RequestOptions<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestOptions")
            .field("protocol", &self.protocol)
            .field("base_url", &"<redacted>")
            .field("api_key", &self.api_key.map(|_| "<redacted>"))
            .field("model", &self.model)
            .field("max_tokens", &self.max_tokens)
            .field("api_version", &self.api_version)
            .field("headers", &self.headers.len())
            .field("stream", &self.stream)
            .finish()
    }
}

/// Headers a caller may never set: they would let user configuration override
/// transport framing, credentials, or the host's own auth decisions.
const RESERVED_HEADERS: &[&str] = &[
    "accept",
    "accept-encoding",
    "anthropic-version",
    "api-key",
    "authorization",
    "connection",
    "content-length",
    "content-type",
    "cookie",
    "host",
    "idempotency-key",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "set-cookie",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "x-api-key",
    "x-goog-api-key",
];

pub(crate) fn is_reserved_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    RESERVED_HEADERS.contains(&name.as_str())
}

/// Build the provider request description for one completion.
///
/// The returned request has no timeout set: the transport's per-attempt timeout
/// applies, and a caller may only lower it.
pub fn build_request(
    options: &RequestOptions<'_>,
    messages: &[Message],
    tools: &[Value],
) -> Result<NetworkRequest, ModelFailure> {
    let endpoint = options.protocol.endpoint(
        options.base_url,
        options.model,
        options.api_version,
        options.stream,
    )?;
    let body = match options.protocol {
        Protocol::OpenaiChat => openai_chat::request_body(options, messages, tools)?,
        Protocol::OpenaiResponses => openai_responses::request_body(options, messages, tools)?,
        Protocol::Anthropic => anthropic::request_body(options, messages, tools)?,
        Protocol::Gemini => gemini::request_body(options, messages, tools)?,
    };
    let mut request = NetworkRequest::new(Method::POST, &endpoint)
        .and_then(|request| request.json(&body))
        .map_err(network_failure)?;
    for (name, value) in options.headers {
        if is_reserved_header(name) {
            return Err(failure(format!(
                "request header `{}` is reserved by the transport",
                name.to_ascii_lowercase()
            )));
        }
        request = request.header(name, value).map_err(network_failure)?;
    }
    // Applied last so caller configuration can never replace credentials or the
    // framing the decoder depends on.
    for (name, value) in protocol_headers(options)? {
        request = request.header(name, &value).map_err(network_failure)?;
    }
    Ok(request)
}

fn protocol_headers(
    options: &RequestOptions<'_>,
) -> Result<Vec<(&'static str, String)>, ModelFailure> {
    let mut headers = Vec::new();
    match options.protocol {
        Protocol::OpenaiChat | Protocol::OpenaiResponses => {
            if let Some(key) = options.api_key {
                headers.push(("authorization", format!("Bearer {key}")));
            }
        }
        Protocol::Anthropic => {
            let version = options
                .api_version
                .unwrap_or(anthropic::DEFAULT_API_VERSION);
            crate::providers::protocol::check_version(version)?;
            headers.push(("anthropic-version", version.to_string()));
            if let Some(key) = options.api_key {
                headers.push(("x-api-key", key.to_string()));
            }
        }
        Protocol::Gemini => {
            // Gemini accepts the key as a header; a query parameter would leak it
            // into request logs and error text.
            if let Some(key) = options.api_key {
                headers.push(("x-goog-api-key", key.to_string()));
            }
        }
    }
    headers.push((
        "accept",
        if options.stream {
            "text/event-stream"
        } else {
            "application/json"
        }
        .to_string(),
    ));
    Ok(headers)
}

/// Parse a complete (non-streamed) provider response body.
pub fn parse_response(protocol: Protocol, body: &[u8]) -> Result<Reply, ModelFailure> {
    let text = std::str::from_utf8(body).map_err(|_| failure("response body is not UTF-8"))?;
    let root: Value =
        serde_json::from_str(text).map_err(|_| failure("response body is not valid JSON"))?;
    match protocol {
        Protocol::OpenaiChat => openai_chat::parse_reply(&root),
        Protocol::OpenaiResponses => openai_responses::parse_reply(&root),
        Protocol::Anthropic => anthropic::parse_reply(&root),
        Protocol::Gemini => gemini::parse_reply(&root),
    }
}

/// Incremental decoder for one streamed provider reply.
///
/// Bytes may arrive in arbitrary slices: [`StreamDecoder::push`] handles split
/// UTF-8 sequences, CRLF pairs, comments and multi-line events, and forwards
/// [`ModelEvent`]s as soon as an event is complete. Deltas are surfaced
/// immediately; nothing is buffered until the whole body arrived.
pub struct StreamDecoder {
    state: Box<dyn StreamState>,
    framer: Framer,
}

impl StreamDecoder {
    pub fn new(protocol: Protocol) -> Self {
        let state: Box<dyn StreamState> = match protocol {
            Protocol::OpenaiChat => Box::new(openai_chat::ChatStream::new()),
            Protocol::OpenaiResponses => Box::new(openai_responses::ResponsesStream::new()),
            Protocol::Anthropic => Box::new(anthropic::MessagesStream::new()),
            Protocol::Gemini => Box::new(gemini::GenerateContentStream::new()),
        };
        Self {
            state,
            framer: Framer::new(),
        }
    }

    /// Feed one transport chunk.
    pub fn push(
        &mut self,
        chunk: &[u8],
        sink: &mut dyn FnMut(ModelEvent),
    ) -> Result<(), ModelFailure> {
        let Self { state, framer } = self;
        let state = state.as_mut();
        framer.push(chunk, &mut |frame: Frame| state.handle(frame, &mut *sink))
    }

    /// Signal end of stream and produce the terminal reply.
    ///
    /// Fails when the provider's terminal success marker is missing, when tool
    /// arguments are incomplete, or when the provider reported an error.
    pub fn finish(self) -> Result<Reply, ModelFailure> {
        self.finish_with_sink(&mut |_event| {})
    }

    /// Flush an EOF-terminated final event to the same live output sink.
    /// Hosts rendering deltas must use this instead of dropping EOF events.
    pub fn finish_with_sink(self, sink: &mut dyn FnMut(ModelEvent)) -> Result<Reply, ModelFailure> {
        let Self {
            mut state,
            mut framer,
        } = self;
        framer.finish(&mut |frame: Frame| state.handle(frame, sink))?;
        state.finish()
    }
}

/// Per-protocol stream state machine behind [`StreamDecoder`].
pub(crate) trait StreamState {
    /// Handle one dispatched SSE event.
    fn handle(
        &mut self,
        frame: Frame,
        sink: &mut dyn FnMut(ModelEvent),
    ) -> Result<(), ModelFailure>;
    /// Validate the terminal marker and build the reply.
    fn finish(self: Box<Self>) -> Result<Reply, ModelFailure>;
}

/// Build a fatal failure.
pub(crate) fn failure(detail: impl Into<String>) -> ModelFailure {
    ModelFailure::new(ModelFailureKind::Fatal, detail)
}

/// Build a retryable transport-style failure.
pub(crate) fn transient(detail: impl Into<String>) -> ModelFailure {
    ModelFailure::new(ModelFailureKind::Transient, detail)
}

/// Build a rate-limit failure.
pub(crate) fn rate_limited(detail: impl Into<String>) -> ModelFailure {
    ModelFailure::new(ModelFailureKind::RateLimit, detail)
}

/// A provider refusal or safety block: retrying blindly would spend the same
/// budget to reach the same block.
pub(crate) fn refused(detail: impl Into<String>) -> ModelFailure {
    ModelFailure::new(ModelFailureKind::Fatal, detail)
}

/// Map a transport error to a redacted model failure.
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

/// Keep only characters that are safe to echo in a diagnostic: provider error
/// text may repeat user input or credentials, so only short machine tokens such
/// as `rate_limit_error` survive.
pub(crate) fn sanitize_token(value: &str) -> Option<String> {
    // API keys themselves often contain only letters, digits and dashes.
    // Character filtering is therefore not redaction: reflect known labels only.
    let known = matches!(
        value,
        "openai_chat"
            | "openai_responses"
            | "anthropic"
            | "gemini"
            | "rate_limit_error"
            | "rate_limit_exceeded"
            | "insufficient_quota"
            | "overloaded_error"
            | "server_error"
            | "api_error"
            | "authentication_error"
            | "permission_error"
            | "invalid_request_error"
            | "context_length_exceeded"
    );
    if known {
        Some(value.to_owned())
    } else {
        None
    }
}

/// Classify a provider error payload without copying its free-text message.
pub(crate) fn provider_error(error: &Value) -> ModelFailure {
    let kind = error
        .get("type")
        .and_then(Value::as_str)
        .and_then(sanitize_token);
    let code = error
        .get("code")
        .and_then(Value::as_str)
        .and_then(sanitize_token);
    let mut detail = String::from("provider reported a stream error");
    if let Some(kind) = &kind {
        detail.push_str(&format!(" (type {kind})"));
    }
    if let Some(code) = &code {
        detail.push_str(&format!(" (code {code})"));
    }
    match kind.as_deref() {
        Some("rate_limit_error") | Some("rate_limit_exceeded") | Some("insufficient_quota") => {
            rate_limited(detail)
        }
        Some("overloaded_error") | Some("server_error") | Some("api_error") => transient(detail),
        _ => failure(detail),
    }
}

/// Parse provider function arguments into a JSON object.
pub(crate) fn arguments_object(raw: &str) -> Result<Value, ModelFailure> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(json!({}));
    }
    let value: Value = serde_json::from_str(trimmed)
        .map_err(|_| failure("tool arguments are not complete JSON"))?;
    if !value.is_object() {
        return Err(failure("tool arguments must be a JSON object"));
    }
    Ok(value)
}

/// Validate arguments that are forwarded verbatim as a JSON string.
pub(crate) fn normalized_arguments(raw: &str) -> Result<String, ModelFailure> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok("{}".to_string());
    }
    arguments_object(trimmed)?;
    Ok(trimmed.to_string())
}

/// A tool definition translated into the protocol-neutral subset.
pub(crate) struct FunctionSpec {
    pub name: String,
    pub description: Option<String>,
    pub parameters: Value,
}

/// Translate outgoing tool schemas, accepting both the OpenAI-nested and the
/// already-flat function form. Unknown tool kinds cannot be represented on the
/// target protocol, so they are rejected rather than sent as something else.
pub(crate) fn function_specs(tools: &[Value]) -> Result<Vec<FunctionSpec>, ModelFailure> {
    let mut specs = Vec::with_capacity(tools.len());
    for tool in tools {
        if let Some(kind) = tool.get("type").and_then(Value::as_str) {
            if kind != "function" {
                return Err(failure(
                    "only function tools can be translated to a provider request",
                ));
            }
        }
        let function = if tool.get("function").is_some() {
            tool.get("function").unwrap_or(tool)
        } else {
            tool
        };
        let name = function
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| failure("tool definition has no name"))?;
        let valid = !name.is_empty()
            && name.len() <= 64
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
        if !valid {
            return Err(failure("tool name contains unsupported characters"));
        }
        let description = function
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string);
        let parameters = function
            .get("parameters")
            .cloned()
            .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
        specs.push(FunctionSpec {
            name,
            description,
            parameters,
        });
    }
    Ok(specs)
}

/// Aggregate streamed tool-call fragments by the provider's stable index.
#[derive(Default)]
pub(crate) struct ToolAccumulator {
    calls: BTreeMap<usize, PartialToolCall>,
}

#[derive(Default)]
struct PartialToolCall {
    id: Option<String>,
    name: String,
    arguments: String,
}

impl ToolAccumulator {
    pub(crate) fn push(
        &mut self,
        index: usize,
        id: Option<&str>,
        name: Option<&str>,
        arguments: &str,
        sink: &mut dyn FnMut(ModelEvent),
    ) -> Result<(), ModelFailure> {
        let entry = self.calls.entry(index).or_default();
        if let Some(id) = id {
            if !id.is_empty() {
                entry.id = Some(id.to_string());
            }
        }
        let name_fragment = name.unwrap_or("");
        entry.name.push_str(name_fragment);
        entry.arguments.push_str(arguments);
        sink(ModelEvent::ToolCallDelta {
            index,
            id: entry.id.clone(),
            name: if name_fragment.is_empty() {
                None
            } else {
                Some(name_fragment.to_string())
            },
            arguments: arguments.to_string(),
        });
        Ok(())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }

    /// Finalize into tool calls. Arguments must be a complete JSON object; a
    /// truncated fragment never becomes an executable call.
    pub(crate) fn into_calls(self) -> Result<Vec<ToolCall>, ModelFailure> {
        let mut calls = Vec::with_capacity(self.calls.len());
        for (index, partial) in self.calls {
            if partial.name.is_empty() {
                return Err(failure("streamed tool call is missing a function name"));
            }
            let arguments = normalized_arguments(&partial.arguments)?;
            calls.push(ToolCall {
                id: partial.id.unwrap_or_else(|| format!("call_{index}")),
                kind: "function".to_string(),
                function: FunctionCall {
                    name: partial.name,
                    arguments,
                },
            });
        }
        Ok(calls)
    }
}

/// Refuse to silently drop provider metadata that the next request needs.
///
/// Only namespaces marked `{"required": true}` are fatal. Everything else is
/// optional presentation or replay sugar and may be dropped, which keeps
/// plaintext cross-provider histories usable.
pub(crate) fn require_replayable_metadata(
    message: &Message,
    protocol: Protocol,
) -> Result<(), ModelFailure> {
    let Some(namespaces) = message
        .provider_metadata
        .as_ref()
        .and_then(Value::as_object)
    else {
        return Ok(());
    };
    for (namespace, payload) in namespaces {
        if namespace == protocol.metadata_namespace() {
            continue;
        }
        let required = payload
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if required {
            let namespace = sanitize_token(namespace).unwrap_or_else(|| "unknown".to_string());
            return Err(failure(format!(
                "conversation carries `{namespace}` server-side metadata that cannot be replayed to `{}`",
                protocol.as_str()
            )));
        }
    }
    Ok(())
}

/// Assemble a reply message with optional replay metadata.
pub(crate) fn reply(
    text: Option<String>,
    calls: Vec<ToolCall>,
    usage: Usage,
    metadata: Option<Value>,
) -> Reply {
    let mut message = Message::assistant_calls(text, calls);
    message.provider_metadata = metadata;
    Reply { message, usage }
}

/// JSON object of a `usage`-like payload, tolerating missing fields.
pub(crate) fn usage_from(
    value: Option<&Value>,
    prompt_field: &str,
    completion_field: &str,
) -> Usage {
    let Some(value) = value else {
        return Usage::default();
    };
    Usage {
        prompt_tokens: value.get(prompt_field).and_then(Value::as_u64).unwrap_or(0) as usize,
        completion_tokens: value
            .get(completion_field)
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize,
        ..Usage::default()
    }
}

/// Read one optional token counter from a usage payload by JSON pointer.
///
/// Providers disagree about where cache accounting lives, so each codec names
/// its own pointer instead of translating one protocol's field into another's.
pub(crate) fn token_field(value: Option<&Value>, pointer: &str) -> usize {
    value
        .and_then(|value| value.pointer(pointer))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize
}

/// OpenAI-style usage: `cached_tokens` is a subset of the reported prompt tokens.
pub(crate) fn usage_with_cached(
    value: Option<&Value>,
    prompt_field: &str,
    completion_field: &str,
    cached_pointer: &str,
) -> Usage {
    let mut usage = usage_from(value, prompt_field, completion_field);
    usage.cached_tokens = token_field(value, cached_pointer);
    usage
}

/// Shared fixtures for the per-protocol codec tests.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) mod test_support {
    use super::RequestOptions;
    use crate::providers::protocol::Protocol;
    use std::collections::BTreeMap;

    pub(crate) fn empty_headers() -> &'static BTreeMap<String, String> {
        static EMPTY: std::sync::OnceLock<BTreeMap<String, String>> = std::sync::OnceLock::new();
        EMPTY.get_or_init(BTreeMap::new)
    }

    pub(crate) fn options(protocol: Protocol, stream: bool) -> RequestOptions<'static> {
        RequestOptions {
            protocol,
            base_url: protocol.default_base_url(),
            api_key: Some("sk-test"),
            model: "test-model",
            max_tokens: 32,
            api_version: None,
            headers: empty_headers(),
            stream,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options<'a>(
        protocol: Protocol,
        headers: &'a BTreeMap<String, String>,
    ) -> RequestOptions<'a> {
        RequestOptions {
            protocol,
            base_url: protocol.default_base_url(),
            api_key: Some("sk-test"),
            model: "test-model",
            max_tokens: 64,
            api_version: None,
            headers,
            stream: false,
        }
    }

    #[test]
    fn reserved_headers_are_rejected() {
        let mut headers = BTreeMap::new();
        headers.insert("host".to_string(), "evil.example".to_string());
        let options = options(Protocol::OpenaiChat, &headers);
        let error = build_request(&options, &[Message::user("hi")], &[]).unwrap_err();
        assert_eq!(error.kind, ModelFailureKind::Fatal);
        assert!(error.detail.contains("reserved"));
    }

    #[test]
    fn caller_headers_cannot_replace_credentials() {
        let mut headers = BTreeMap::new();
        headers.insert("openai-organization".to_string(), "org-1".to_string());
        let options = options(Protocol::OpenaiChat, &headers);
        let request = build_request(&options, &[Message::user("hi")], &[]).unwrap();
        assert_eq!(request.headers.get("openai-organization").unwrap(), "org-1");
        assert_eq!(
            request.headers.get("authorization").unwrap(),
            "Bearer sk-test"
        );
        assert_eq!(
            request.headers.get("accept").unwrap(),
            "application/json",
            "the decoder's framing header must not be caller-controlled"
        );
    }

    #[test]
    fn each_protocol_uses_its_own_auth_header() {
        let headers = BTreeMap::new();
        let anthropic = build_request(
            &options(Protocol::Anthropic, &headers),
            &[Message::user("hi")],
            &[],
        )
        .unwrap();
        assert_eq!(anthropic.headers.get("x-api-key").unwrap(), "sk-test");
        assert_eq!(
            anthropic.headers.get("anthropic-version").unwrap(),
            anthropic::DEFAULT_API_VERSION
        );
        assert!(anthropic.headers.get("authorization").is_none());

        let gemini = build_request(
            &options(Protocol::Gemini, &headers),
            &[Message::user("hi")],
            &[],
        )
        .unwrap();
        assert_eq!(gemini.headers.get("x-goog-api-key").unwrap(), "sk-test");
        assert!(
            !gemini.url.query().unwrap_or_default().contains("key="),
            "the Gemini key must never travel in the query string"
        );
    }

    #[test]
    fn streaming_requests_ask_for_event_streams() {
        let headers = BTreeMap::new();
        let mut options = options(Protocol::Anthropic, &headers);
        options.stream = true;
        let request = build_request(&options, &[Message::user("hi")], &[]).unwrap();
        assert_eq!(request.headers.get("accept").unwrap(), "text/event-stream");
        assert_eq!(request.url.path(), "/v1/messages");
    }

    #[test]
    fn required_foreign_metadata_is_not_dropped_silently() {
        let headers = BTreeMap::new();
        let message = Message::assistant("thinking done").with_provider_metadata(json!({
            "anthropic": {"required": true, "blocks": []},
        }));
        let options = options(Protocol::OpenaiChat, &headers);
        let error = build_request(&options, std::slice::from_ref(&message), &[]).unwrap_err();
        assert!(error.detail.contains("cannot be replayed"));
        assert!(
            !error.detail.contains("anthropic-version"),
            "the diagnostic must stay redacted"
        );

        let mut optional = message;
        optional.provider_metadata = Some(json!({"anthropic": {"required": false}}));
        assert!(build_request(&options, &[optional], &[]).is_ok());
    }

    #[test]
    fn streaming_decoder_accepts_anything_from_one_byte_chunks() {
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"héllo\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\" 世界\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let mut decoder = StreamDecoder::new(Protocol::OpenaiChat);
        let mut text = String::new();
        for byte in body.as_bytes() {
            decoder
                .push(&[*byte], &mut |event| {
                    if let ModelEvent::TextDelta(delta) = event {
                        text.push_str(&delta);
                    }
                })
                .unwrap();
        }
        let reply = decoder.finish().unwrap();
        assert_eq!(text, "héllo 世界");
        assert_eq!(reply.message.content.as_deref(), Some("héllo 世界"));
    }

    #[test]
    fn parse_response_rejects_non_json_bodies() {
        let error = parse_response(Protocol::Anthropic, b"<html>").unwrap_err();
        assert_eq!(error.kind, ModelFailureKind::Fatal);
        assert!(!error.detail.contains("html"));
    }

    #[test]
    fn tool_accumulator_requires_complete_json_arguments() {
        let mut accumulator = ToolAccumulator::default();
        let mut sink = |_event: ModelEvent| {};
        accumulator
            .push(0, Some("c1"), Some("echo"), "{\"text\":", &mut sink)
            .unwrap();
        let error = accumulator.into_calls().unwrap_err();
        assert!(error.detail.contains("not complete JSON"));
    }
}

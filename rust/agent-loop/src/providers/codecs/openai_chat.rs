//! OpenAI Chat Completions codec.
//!
//! Request: `POST {base}/chat/completions`, base being the API root
//! (`https://api.openai.com/v1` by default).
//!
//! Response: `choices[0].message` plus `usage`.
//!
//! Stream: `text/event-stream`, one JSON document per `data:` line, terminated
//! by `data: [DONE]`. Arguments of streamed tool calls arrive as fragments keyed
//! by `index` and only become tool calls after the terminal marker, once the
//! assembled arguments are a complete JSON object.
//!
//! Supported subset: string content, `refusal`, `tool_calls` with string-JSON
//! `function.arguments`, `finish_reason`, `usage`. Multimodal content arrays
//! beyond text parts, `n > 1`, logprobs and audio parts are not decoded.
//!
//! No opaque metadata is needed to replay a Chat Completions turn: a turn is
//! fully described by [`ToolCall`]. The codec therefore writes no
//! `provider_metadata` and never serializes metadata into a request body.

use super::sse::Frame;
use super::{
    failure, function_specs, normalized_arguments, provider_error, refused,
    require_replayable_metadata, usage_with_cached, FunctionSpec, RequestOptions, StreamState,
    ToolAccumulator,
};
use crate::model::{FunctionCall, Message, ModelEvent, ModelFailure, Reply, Role, ToolCall, Usage};
use crate::providers::protocol::Protocol;
use serde_json::{json, Map, Value};

/// Encode the request body.
pub fn request_body(
    options: &RequestOptions<'_>,
    messages: &[Message],
    tools: &[Value],
) -> Result<Value, ModelFailure> {
    let mut body = Map::new();
    body.insert("model".into(), Value::String(options.model.to_string()));
    body.insert("stream".into(), Value::Bool(options.stream));
    if options.max_tokens > 0 {
        body.insert("max_tokens".into(), Value::from(options.max_tokens));
    }
    if options.stream {
        // Without this, OpenAI-compatible servers omit the final usage chunk.
        body.insert("stream_options".into(), json!({"include_usage": true}));
    }
    let mut items = Vec::with_capacity(messages.len());
    for message in messages {
        items.push(message_item(message)?);
    }
    body.insert("messages".into(), Value::Array(items));
    if !tools.is_empty() {
        let mut definitions = Vec::new();
        for spec in function_specs(tools)? {
            definitions.push(chat_tool(spec));
        }
        body.insert("tools".into(), Value::Array(definitions));
        body.insert("tool_choice".into(), Value::String("auto".to_string()));
    }
    Ok(Value::Object(body))
}

fn chat_tool(spec: FunctionSpec) -> Value {
    let mut function = Map::new();
    function.insert("name".into(), Value::String(spec.name));
    if let Some(description) = spec.description {
        function.insert("description".into(), Value::String(description));
    }
    function.insert("parameters".into(), spec.parameters);
    json!({"type": "function", "function": Value::Object(function)})
}

/// Encode one history message. The body is assembled field by field, so provider
/// metadata can never leak into a Chat Completions request.
fn message_item(message: &Message) -> Result<Value, ModelFailure> {
    require_replayable_metadata(message, Protocol::OpenaiChat)?;
    let mut item = Map::new();
    match message.role {
        Role::System => {
            item.insert("role".into(), Value::String("system".to_string()));
            item.insert("content".into(), Value::String(message.text().to_string()));
        }
        Role::User => {
            item.insert("role".into(), Value::String("user".to_string()));
            item.insert("content".into(), Value::String(message.text().to_string()));
        }
        Role::Assistant => {
            item.insert("role".into(), Value::String("assistant".to_string()));
            let content = if message.content.is_none() && !message.tool_calls.is_empty() {
                Value::Null
            } else {
                Value::String(message.text().to_string())
            };
            item.insert("content".into(), content);
            if !message.tool_calls.is_empty() {
                let mut calls = Vec::with_capacity(message.tool_calls.len());
                for call in &message.tool_calls {
                    // `arguments` is already the JSON-string form this protocol
                    // expects; validating it keeps a corrupt history from being
                    // replayed as an unparseable call.
                    normalized_arguments(&call.function.arguments)?;
                    calls.push(json!({
                        "id": call.id,
                        "type": "function",
                        "function": {
                            "name": call.function.name,
                            "arguments": call.function.arguments,
                        },
                    }));
                }
                item.insert("tool_calls".into(), Value::Array(calls));
            }
        }
        Role::Tool => {
            let id = message
                .tool_call_id
                .as_deref()
                .ok_or_else(|| failure("tool message is missing its call id"))?;
            item.insert("role".into(), Value::String("tool".to_string()));
            item.insert("tool_call_id".into(), Value::String(id.to_string()));
            item.insert("content".into(), Value::String(message.text().to_string()));
        }
    }
    Ok(Value::Object(item))
}

/// Decode a complete (non-streamed) reply.
pub fn parse_reply(root: &Value) -> Result<Reply, ModelFailure> {
    if let Some(error) = root.get("error") {
        if !error.is_null() {
            return Err(provider_error(error));
        }
    }
    let choice = root
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .ok_or_else(|| failure("chat response has no choices"))?;
    let message = choice
        .get("message")
        .ok_or_else(|| failure("chat response has no message"))?;
    let finish = choice.get("finish_reason").and_then(Value::as_str);
    let text = content_text(message);
    let calls = parse_calls(message.get("tool_calls"))?;
    let usage = usage_with_cached(
        root.get("usage"),
        "prompt_tokens",
        "completion_tokens",
        "/prompt_tokens_details/cached_tokens",
    );
    validated_reply(finish, text, calls, usage)
}

fn content_text(message: &Value) -> Option<String> {
    let mut text = match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => {
            let mut joined = String::new();
            for part in parts {
                if let Some(piece) = part.get("text").and_then(Value::as_str) {
                    joined.push_str(piece);
                }
            }
            joined
        }
        _ => String::new(),
    };
    if let Some(refusal) = message.get("refusal").and_then(Value::as_str) {
        text.push_str(refusal);
    }
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn parse_calls(calls: Option<&Value>) -> Result<Vec<ToolCall>, ModelFailure> {
    let Some(calls) = calls.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut parsed = Vec::with_capacity(calls.len());
    for call in calls {
        let function = call
            .get("function")
            .ok_or_else(|| failure("tool call has no function object"))?;
        let name = function
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| failure("tool call has no function name"))?;
        let arguments = match function.get("arguments") {
            Some(Value::String(raw)) => raw.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        let arguments = normalized_arguments(&arguments)?;
        let id = call
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("call_{}", parsed.len()));
        parsed.push(ToolCall {
            id,
            kind: "function".to_string(),
            function: FunctionCall {
                name: name.to_string(),
                arguments,
            },
        });
    }
    Ok(parsed)
}

/// Shared terminal validation: a refusal is never retried, and a truncated tool
/// call never becomes executable.
fn validated_reply(
    finish: Option<&str>,
    text: Option<String>,
    calls: Vec<ToolCall>,
    usage: Usage,
) -> Result<Reply, ModelFailure> {
    match finish {
        Some("content_filter") => return Err(refused("provider blocked the output content")),
        Some("length") if !calls.is_empty() => {
            return Err(failure(
                "response was truncated before its tool arguments completed",
            ))
        }
        _ => {}
    }
    Ok(super::reply(text, calls, usage, None))
}

/// Streaming state for one Chat Completions reply.
pub struct ChatStream {
    text: String,
    tools: ToolAccumulator,
    usage: Usage,
    finish: Option<String>,
    done: bool,
}

impl Default for ChatStream {
    fn default() -> Self {
        Self::new()
    }
}

impl ChatStream {
    pub fn new() -> Self {
        Self {
            text: String::new(),
            tools: ToolAccumulator::default(),
            usage: Usage::default(),
            finish: None,
            done: false,
        }
    }
}

impl StreamState for ChatStream {
    fn handle(
        &mut self,
        frame: Frame,
        sink: &mut dyn FnMut(ModelEvent),
    ) -> Result<(), ModelFailure> {
        if self.done {
            return Ok(());
        }
        if frame.data.trim() == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let root: Value = serde_json::from_str(&frame.data)
            .map_err(|_| failure("stream event is not valid JSON"))?;
        if let Some(error) = root.get("error") {
            if !error.is_null() {
                return Err(provider_error(error));
            }
        }
        if let Some(usage) = root.get("usage").filter(|value| !value.is_null()) {
            self.usage = usage_with_cached(
                Some(usage),
                "prompt_tokens",
                "completion_tokens",
                "/prompt_tokens_details/cached_tokens",
            );
            sink(ModelEvent::Usage(self.usage));
        }
        let Some(choice) = root
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            return Ok(());
        };
        if let Some(delta) = choice.get("delta") {
            if let Some(chunk) = delta.get("content").and_then(Value::as_str) {
                if !chunk.is_empty() {
                    self.text.push_str(chunk);
                    sink(ModelEvent::TextDelta(chunk.to_string()));
                }
            }
            // A refusal is content, never a tool call, and never retried.
            if let Some(refusal) = delta.get("refusal").and_then(Value::as_str) {
                if !refusal.is_empty() {
                    self.text.push_str(refusal);
                    sink(ModelEvent::TextDelta(refusal.to_string()));
                }
            }
            if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    let index = call
                        .get("index")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| failure("streamed tool delta has no index"))?
                        as usize;
                    let id = call.get("id").and_then(Value::as_str);
                    let name = call.pointer("/function/name").and_then(Value::as_str);
                    let arguments = call
                        .pointer("/function/arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    self.tools.push(index, id, name, arguments, sink)?;
                }
            }
        }
        if let Some(finish) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish = Some(finish.to_string());
        }
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<Reply, ModelFailure> {
        let state = *self;
        if !state.done {
            return Err(failure(
                "chat stream ended without its terminal [DONE] marker",
            ));
        }
        let finish = state
            .finish
            .ok_or_else(|| failure("chat stream ended without a finish_reason"))?;
        if finish == "length" && !state.tools.is_empty() {
            return Err(failure(
                "tool arguments were truncated before the response completed",
            ));
        }
        let calls = state.tools.into_calls()?;
        let text = if state.text.is_empty() {
            None
        } else {
            Some(state.text)
        };
        validated_reply(Some(&finish), text, calls, state.usage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ModelFailureKind;
    use crate::providers::codecs::test_support::options;
    use crate::providers::codecs::{arguments_object, StreamDecoder};

    fn decode(chunks: &[&str]) -> (Vec<ModelEvent>, Result<Reply, ModelFailure>) {
        let mut decoder = StreamDecoder::new(Protocol::OpenaiChat);
        let mut events = Vec::new();
        for chunk in chunks {
            if let Err(error) = decoder.push(chunk.as_bytes(), &mut |event| events.push(event)) {
                return (events, Err(error));
            }
        }
        let reply = decoder.finish();
        (events, reply)
    }

    #[test]
    fn request_body_carries_only_known_fields() {
        let message = Message::assistant("hi")
            .with_provider_metadata(json!({"anthropic": {"required": false}}));
        let body = request_body(&options(Protocol::OpenaiChat, false), &[message], &[]).unwrap();
        let encoded = serde_json::to_string(&body).unwrap();
        assert!(!encoded.contains("provider_metadata"));
        assert!(!encoded.contains("anthropic"));
        assert_eq!(body["messages"][0]["role"], "assistant");
        assert_eq!(body["stream"], false);
        // The fixture asks for 32 tokens, so the ceiling must be forwarded.
        assert_eq!(body["max_tokens"], 32);
    }

    #[test]
    fn tool_turn_round_trip_keeps_call_ids_and_arguments() {
        let call = ToolCall {
            id: "call_1".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "echo".into(),
                arguments: "{\"text\":\"hi\"}".into(),
            },
        };
        let body = request_body(
            &options(Protocol::OpenaiChat, false),
            &[
                Message::system("be nice"),
                Message::user("hello"),
                Message::assistant_calls(None, vec![call]),
                Message::tool("call_1", "echo", "{\"ok\":true}"),
            ],
            &[],
        )
        .unwrap();
        assert_eq!(body["messages"][2]["tool_calls"][0]["id"], "call_1");
        assert_eq!(body["messages"][2]["content"], Value::Null);
        assert_eq!(body["messages"][2]["tool_calls"][0]["type"], "function");
        assert_eq!(body["messages"][3]["role"], "tool");
        assert_eq!(body["messages"][3]["tool_call_id"], "call_1");
        assert_eq!(body["messages"][3]["content"], "{\"ok\":true}");
    }

    #[test]
    fn streamed_tool_arguments_are_reassembled_by_index() {
        let (events, reply) = decode(&[
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",",
            "\"function\":{\"name\":\"ec\",\"arguments\":\"{\\\"x\\\":\"}}]}}]}\n\ndata: {\"choi",
            "ces\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"ho\",",
            "\"arguments\":\"1}\"}}]}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
        ]);
        let reply = reply.unwrap();
        assert_eq!(reply.message.tool_calls.len(), 1);
        assert_eq!(reply.message.tool_calls[0].id, "c1");
        assert_eq!(reply.message.tool_calls[0].function.name, "echo");
        assert_eq!(
            reply.message.tool_calls[0].parsed_arguments().unwrap()["x"],
            1
        );
        assert!(events
            .iter()
            .any(|event| matches!(event, ModelEvent::ToolCallDelta { .. })));
    }

    #[test]
    fn multibyte_text_survives_fragmented_streams() {
        let (events, reply) = decode(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"héllo",
            " 世界\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        ]);
        assert_eq!(
            reply.unwrap().message.content.as_deref(),
            Some("héllo 世界")
        );
        let text: String = events
            .iter()
            .filter_map(|event| match event {
                ModelEvent::TextDelta(delta) => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "héllo 世界");
    }

    #[test]
    fn missing_terminal_marker_is_an_error() {
        let (_, reply) = decode(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"half\"},\"finish_reason\":\"stop\"}]}\n\n",
        ]);
        let error = reply.unwrap_err();
        assert_eq!(error.kind, ModelFailureKind::Fatal);
        assert!(error.detail.contains("[DONE]"));
    }

    #[test]
    fn error_event_after_partial_text_is_reported_without_leaking_detail() {
        let (events, reply) = decode(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
            "data: {\"error\":{\"type\":\"invalid_request_error\",\"message\":\"secret prompt\"}}\n\n",
        ]);
        assert_eq!(
            events[0],
            ModelEvent::TextDelta("partial".to_string()),
            "text before the error is still delivered"
        );
        let error = reply.unwrap_err();
        assert_eq!(error.kind, ModelFailureKind::Fatal);
        assert!(!error.detail.contains("secret prompt"));
        assert!(error.detail.contains("invalid_request_error"));
    }

    #[test]
    fn incomplete_tool_arguments_never_become_calls() {
        let (_, reply) = decode(&[
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"echo\",\"arguments\":\"{\\\"x\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
        ]);
        let error = reply.unwrap_err();
        assert_eq!(error.kind, ModelFailureKind::Fatal);
        assert!(error.detail.contains("not complete JSON"));
    }

    #[test]
    fn token_limited_tool_calls_are_not_executed() {
        let (_, reply) = decode(&[
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"echo\",\"arguments\":\"{\\\"x\\\":1}\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\ndata: [DONE]\n\n",
        ]);
        let error = reply.unwrap_err();
        assert!(error.detail.contains("truncated"));
    }

    #[test]
    fn usage_from_stream_chunk_is_reported() {
        let (events, reply) = decode(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":3}}\n\n",
            "data: [DONE]\n\n",
        ]);
        let usage = Usage {
            prompt_tokens: 11,
            completion_tokens: 3,
            ..Usage::default()
        };
        assert!(events.contains(&ModelEvent::Usage(usage)));
        assert_eq!(reply.unwrap().usage.total(), 14);
    }

    #[test]
    fn cached_prompt_tokens_are_a_subset_of_prompt_tokens() {
        let root = json!({
            "choices": [{"message": {"role": "assistant", "content": "done"}, "finish_reason": "stop"}],
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 7,
                "prompt_tokens_details": {"cached_tokens": 64}
            }
        });
        let reply = parse_reply(&root).unwrap();
        assert_eq!(reply.usage.prompt_tokens, 100);
        assert_eq!(reply.usage.cached_tokens, 64);
        assert_eq!(reply.usage.uncached_tokens(), 36);
    }

    #[test]
    fn streamed_cached_prompt_tokens_reach_the_usage_event() {
        let (events, reply) = decode(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":7,\"prompt_tokens_details\":{\"cached_tokens\":64}}}\n\n",
            "data: [DONE]\n\n",
        ]);
        let expected = Usage {
            prompt_tokens: 100,
            completion_tokens: 7,
            cached_tokens: 64,
            ..Usage::default()
        };
        assert!(events.contains(&ModelEvent::Usage(expected)));
        assert_eq!(reply.unwrap().usage.cached_tokens, 64);
    }

    #[test]
    fn content_filter_is_a_refusal_not_a_retry() {
        let root = json!({
            "choices": [{"message": {"content": null}, "finish_reason": "content_filter"}],
        });
        let error = parse_reply(&root).unwrap_err();
        assert_eq!(error.kind, ModelFailureKind::Fatal);
        assert!(error.detail.contains("blocked"));
    }

    #[test]
    fn non_object_arguments_are_rejected() {
        assert!(arguments_object("[1,2]").is_err());
        assert!(arguments_object(" ").is_ok());
    }
}

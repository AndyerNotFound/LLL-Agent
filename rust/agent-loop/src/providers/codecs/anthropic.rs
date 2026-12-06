//! Native Messages text/tool codec. All transport remains in `network`.
use super::{
    arguments_object, failure, function_specs, provider_error, reply, require_replayable_metadata,
    token_field, usage_from, Frame, RequestOptions, StreamState,
};
use crate::model::{FunctionCall, Message, ModelEvent, ModelFailure, Reply, Role, ToolCall, Usage};
use crate::providers::Protocol;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const DEFAULT_API_VERSION: &str = "2023-06-01";
pub const DEFAULT_MAX_TOKENS: u32 = 1024;

/// Normalize Messages usage to the shared accounting shape.
///
/// Anthropic reports `input_tokens` separately from cache reads and writes; the
/// total billed input is their sum. Keeping `prompt_tokens` as that total makes
/// the compaction threshold comparable with protocols that include cache hits in
/// their prompt count.
fn messages_usage(value: Option<&Value>) -> Usage {
    let mut usage = usage_from(value, "input_tokens", "output_tokens");
    let read = token_field(value, "/cache_read_input_tokens");
    let write = token_field(value, "/cache_creation_input_tokens");
    usage.prompt_tokens = usage
        .prompt_tokens
        .saturating_add(read)
        .saturating_add(write);
    usage.cached_tokens = read;
    usage.cache_write_tokens = write;
    usage
}

pub fn request_body(
    options: &RequestOptions<'_>,
    messages: &[Message],
    tools: &[Value],
) -> Result<Value, ModelFailure> {
    let mut system = Vec::new();
    let mut history: Vec<Value> = Vec::new();
    for message in messages {
        require_replayable_metadata(message, Protocol::Anthropic)?;
        if message.role == Role::System {
            system.push(message.text());
            continue;
        }
        let role = if message.role == Role::Assistant {
            "assistant"
        } else {
            "user"
        };
        let blocks = if message.role == Role::Assistant {
            if let Some(blocks) = message
                .metadata_for("anthropic")
                .and_then(|metadata| metadata.get("blocks"))
                .and_then(Value::as_array)
            {
                blocks.clone()
            } else {
                let mut blocks = Vec::new();
                if !message.text().is_empty() {
                    blocks.push(json!({"type":"text","text":message.text()}));
                }
                for call in &message.tool_calls {
                    blocks.push(json!({"type":"tool_use","id":call.id,"name":call.function.name,"input":arguments_object(&call.function.arguments)?}));
                }
                blocks
            }
        } else if message.role == Role::Tool {
            let id = message
                .tool_call_id
                .as_deref()
                .ok_or_else(|| failure("tool result has no call id"))?;
            vec![json!({"type":"tool_result","tool_use_id":id,"content":message.text()})]
        } else {
            vec![json!({"type":"text","text":message.text()})]
        };
        let merge = history.last().is_some_and(|item| item["role"] == role);
        if merge {
            let last = history
                .last_mut()
                .ok_or_else(|| failure("invalid Messages history"))?;
            last["content"]
                .as_array_mut()
                .ok_or_else(|| failure("invalid Messages history"))?
                .extend(blocks);
        } else {
            history.push(json!({"role":role,"content":blocks}));
        }
    }
    let mut body = json!({"model":options.model,"messages":history,"stream":options.stream,
        "max_tokens":if options.max_tokens == 0 {DEFAULT_MAX_TOKENS} else {options.max_tokens}});
    if !system.is_empty() {
        body["system"] = json!(system.join("\n"));
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(function_specs(tools)?.into_iter().map(|spec|
            json!({"name":spec.name,"description":spec.description.unwrap_or_default(),"input_schema":spec.parameters})).collect());
    }
    Ok(body)
}

pub fn parse_reply(root: &Value) -> Result<Reply, ModelFailure> {
    if let Some(error) = root.get("error").filter(|error| !error.is_null()) {
        return Err(provider_error(error));
    }
    let blocks = root
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| failure("Messages response has no content blocks"))?;
    let mut text = String::new();
    let mut calls = Vec::new();
    let mut ids = BTreeSet::new();
    let mut required = false;
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => text.push_str(
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| failure("invalid text block"))?,
            ),
            Some("tool_use") => {
                let id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| failure("tool use has no id"))?;
                if !ids.insert(id) {
                    return Err(failure("duplicate tool-use id"));
                }
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .ok_or_else(|| failure("tool use has no name"))?;
                let input = block
                    .get("input")
                    .filter(|input| input.is_object())
                    .ok_or_else(|| failure("tool input is not a JSON object"))?;
                calls.push(ToolCall {
                    id: id.into(),
                    kind: "function".into(),
                    function: FunctionCall {
                        name: name.into(),
                        arguments: input.to_string(),
                    },
                });
            }
            Some("thinking") | Some("redacted_thinking") => required = true,
            _ => return Err(failure("unsupported Messages content block")),
        }
    }
    if root.get("stop_reason").and_then(Value::as_str) == Some("max_tokens") && !calls.is_empty() {
        return Err(failure(
            "tool use was interrupted by the output token limit",
        ));
    }
    let metadata = required.then(|| json!({"anthropic":{"required":true,"blocks":blocks}}));
    Ok(reply(
        (!text.is_empty()).then_some(text),
        calls,
        messages_usage(root.get("usage")),
        metadata,
    ))
}

struct Block {
    value: Value,
    arguments: String,
    stopped: bool,
}
#[derive(Default)]
pub struct MessagesStream {
    blocks: BTreeMap<usize, Block>,
    started: bool,
    done: bool,
    stop: Option<String>,
    usage: Usage,
}
impl MessagesStream {
    pub fn new() -> Self {
        Self::default()
    }
}

impl StreamState for MessagesStream {
    fn handle(
        &mut self,
        frame: Frame,
        sink: &mut dyn FnMut(ModelEvent),
    ) -> Result<(), ModelFailure> {
        let root: Value = serde_json::from_str(&frame.data)
            .map_err(|_| failure("invalid Messages stream JSON"))?;
        let kind = root
            .get("type")
            .and_then(Value::as_str)
            .or(frame.event.as_deref())
            .unwrap_or("");
        if kind == "ping" {
            return Ok(());
        }
        if kind == "error" {
            return Err(provider_error(root.get("error").unwrap_or(&root)));
        }
        if self.done {
            return Err(failure("Messages events arrived after message_stop"));
        }
        match kind {
            "message_start" => {
                if self.started {
                    return Err(failure("duplicate message_start"));
                }
                self.started = true;
                self.usage = messages_usage(root.pointer("/message/usage"));
            }
            "content_block_start" => {
                if !self.started {
                    return Err(failure("content block arrived before message_start"));
                }
                let index = event_index(&root)?;
                if self.blocks.contains_key(&index) {
                    return Err(failure("duplicate content block index"));
                }
                let value = root
                    .get("content_block")
                    .cloned()
                    .ok_or_else(|| failure("stream has no content block"))?;
                match value["type"].as_str() {
                    Some("text") => {
                        if let Some(text) = value["text"].as_str().filter(|text| !text.is_empty()) {
                            sink(ModelEvent::TextDelta(text.into()));
                        }
                    }
                    Some("tool_use") => sink(ModelEvent::ToolCallDelta {
                        index,
                        id: value["id"].as_str().map(str::to_owned),
                        name: value["name"].as_str().map(str::to_owned),
                        arguments: String::new(),
                    }),
                    Some("thinking") | Some("redacted_thinking") => {}
                    _ => return Err(failure("unsupported streamed content block")),
                }
                self.blocks.insert(
                    index,
                    Block {
                        value,
                        arguments: String::new(),
                        stopped: false,
                    },
                );
            }
            "content_block_delta" => {
                let index = event_index(&root)?;
                let block = self
                    .blocks
                    .get_mut(&index)
                    .filter(|block| !block.stopped)
                    .ok_or_else(|| failure("delta references no active block"))?;
                let delta = &root["delta"];
                match delta["type"].as_str() {
                    Some("text_delta") if block.value["type"] == "text" => {
                        let text = delta["text"]
                            .as_str()
                            .ok_or_else(|| failure("text delta has no text"))?;
                        append(&mut block.value, "text", text)?;
                        sink(ModelEvent::TextDelta(text.into()));
                    }
                    Some("input_json_delta") if block.value["type"] == "tool_use" => {
                        let arguments = delta["partial_json"]
                            .as_str()
                            .ok_or_else(|| failure("tool delta has no JSON fragment"))?;
                        block.arguments.push_str(arguments);
                        sink(ModelEvent::ToolCallDelta {
                            index,
                            id: None,
                            name: None,
                            arguments: arguments.into(),
                        });
                    }
                    Some("thinking_delta") if block.value["type"] == "thinking" => append(
                        &mut block.value,
                        "thinking",
                        delta["thinking"]
                            .as_str()
                            .ok_or_else(|| failure("invalid thinking delta"))?,
                    )?,
                    Some("signature_delta") if block.value["type"] == "thinking" => append(
                        &mut block.value,
                        "signature",
                        delta["signature"]
                            .as_str()
                            .ok_or_else(|| failure("invalid signature delta"))?,
                    )?,
                    _ => return Err(failure("unsupported or mismatched content delta")),
                }
            }
            "content_block_stop" => {
                let index = event_index(&root)?;
                let block = self
                    .blocks
                    .get_mut(&index)
                    .filter(|block| !block.stopped)
                    .ok_or_else(|| failure("stop references no active block"))?;
                if block.value["type"] == "tool_use" && !block.arguments.is_empty() {
                    block.value["input"] = arguments_object(&block.arguments)?;
                }
                block.stopped = true;
            }
            "message_delta" => {
                self.stop = root
                    .pointer("/delta/stop_reason")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if let Some(tokens) = root.pointer("/usage/output_tokens").and_then(Value::as_u64) {
                    self.usage.completion_tokens = tokens as usize;
                }
                sink(ModelEvent::Usage(self.usage));
            }
            "message_stop" => self.done = true,
            _ => return Err(failure("unsupported Messages stream event")),
        }
        Ok(())
    }
    fn finish(self: Box<Self>) -> Result<Reply, ModelFailure> {
        if !self.started
            || !self.done
            || self.stop.is_none()
            || self.blocks.values().any(|block| !block.stopped)
        {
            return Err(failure(
                "Messages stream ended before a complete message_stop",
            ));
        }
        let blocks: Vec<Value> = self.blocks.into_values().map(|block| block.value).collect();
        // Reconstruct the same accounting `parse_reply` would have seen on the wire:
        // `input_tokens` excludes cache reads and writes, which are carried separately.
        let uncached_input = self
            .usage
            .prompt_tokens
            .saturating_sub(self.usage.cached_tokens)
            .saturating_sub(self.usage.cache_write_tokens);
        parse_reply(
            &json!({"content":blocks,"stop_reason":self.stop,"usage":{
                "input_tokens":uncached_input,
                "output_tokens":self.usage.completion_tokens,
                "cache_read_input_tokens":self.usage.cached_tokens,
                "cache_creation_input_tokens":self.usage.cache_write_tokens
            }}),
        )
    }
}
fn event_index(root: &Value) -> Result<usize, ModelFailure> {
    root["index"]
        .as_u64()
        .and_then(|index| usize::try_from(index).ok())
        .ok_or_else(|| failure("invalid content block index"))
}
fn append(block: &mut Value, field: &str, value: &str) -> Result<(), ModelFailure> {
    if block.get(field).is_none() {
        block[field] = json!("");
    }
    let text = block[field]
        .as_str()
        .ok_or_else(|| failure("invalid string in streamed block"))?;
    block[field] = json!(format!("{text}{value}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::codecs::{test_support::options, StreamDecoder};
    use serde_json::json;
    #[test]
    fn native_tool_history_and_signed_thinking_round_trip() {
        let response = json!({"content":[{"type":"thinking","thinking":"private reasoning","signature":"opaque-signature"},
            {"type":"tool_use","id":"c1","name":"echo","input":{"text":"hello"}}],"stop_reason":"tool_use","usage":{"input_tokens":2,"output_tokens":3}});
        let parsed = parse_reply(&response).unwrap();
        let history = [
            Message::system("instructions"),
            parsed.message,
            Message::tool("c1", "echo", "result"),
        ];
        let body = request_body(&options(Protocol::Anthropic, false), &history, &[]).unwrap();
        assert_eq!(body["system"], "instructions");
        assert_eq!(
            body["messages"][0]["content"][0]["signature"],
            "opaque-signature"
        );
        assert_eq!(body["messages"][1]["content"][0]["tool_use_id"], "c1");
    }
    #[test]
    fn cache_reads_and_writes_are_normalized_into_prompt_tokens() {
        let response = json!({
            "content": [{"type": "text", "text": "ok"}],
            "stop_reason": "end_turn",
            "usage": {
                "input_tokens": 10,
                "output_tokens": 3,
                "cache_read_input_tokens": 30,
                "cache_creation_input_tokens": 5
            }
        });
        let reply = parse_reply(&response).unwrap();
        assert_eq!(reply.usage.prompt_tokens, 45);
        assert_eq!(reply.usage.cached_tokens, 30);
        assert_eq!(reply.usage.cache_write_tokens, 5);
        assert_eq!(reply.usage.uncached_tokens(), 10);
    }
    #[test]
    fn streamed_cache_accounting_survives_the_terminal_reply() {
        let events = [
            json!({"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":30,"cache_creation_input_tokens":5}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}),
            json!({"type":"message_stop"}),
        ];
        let wire: String = events
            .iter()
            .map(|event| format!("data: {event}\n\n"))
            .collect();
        let mut decoder = StreamDecoder::new(Protocol::Anthropic);
        for byte in wire.as_bytes() {
            decoder.push(&[*byte], &mut |_| {}).unwrap();
        }
        let usage = decoder.finish().unwrap().usage;
        assert_eq!(usage.prompt_tokens, 45);
        assert_eq!(usage.cached_tokens, 30);
        assert_eq!(usage.cache_write_tokens, 5);
        assert_eq!(usage.uncached_tokens(), 10);
    }
    #[test]
    fn fragmented_stream_emits_text_and_requires_terminal_message() {
        let events = [
            json!({"type":"message_start","message":{"usage":{"input_tokens":2}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"héllo"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}),
            json!({"type":"message_stop"}),
        ];
        let wire: String = events
            .iter()
            .map(|event| format!("data: {event}\n\n"))
            .collect();
        let mut decoder = StreamDecoder::new(Protocol::Anthropic);
        let mut text = String::new();
        for byte in wire.as_bytes() {
            decoder
                .push(&[*byte], &mut |event| {
                    if let ModelEvent::TextDelta(part) = event {
                        text.push_str(&part)
                    }
                })
                .unwrap();
        }
        assert_eq!(decoder.finish().unwrap().usage.completion_tokens, 3);
        assert_eq!(text, "héllo");
        let mut truncated = StreamDecoder::new(Protocol::Anthropic);
        truncated
            .push(format!("data: {}\n\n", events[0]).as_bytes(), &mut |_| {})
            .unwrap();
        assert!(truncated.finish().is_err());
    }
    #[test]
    fn interrupted_tool_blocks_are_never_executable() {
        assert!(parse_reply(&json!({"content":[{"type":"tool_use","id":"c","name":"echo","input":{}}],"stop_reason":"max_tokens"})).is_err());
        let mut stream = StreamDecoder::new(Protocol::Anthropic);
        assert!(stream
            .push(
                b"data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}\n\n",
                &mut |_| {}
            )
            .is_err());
    }
}

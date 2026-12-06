//! Stateless Responses codec. Encrypted reasoning items survive local replay.
use super::{
    arguments_object, failure, function_specs, normalized_arguments, provider_error, reply,
    require_replayable_metadata, usage_with_cached, Frame, RequestOptions, StreamState,
};
use crate::model::{FunctionCall, Message, ModelEvent, ModelFailure, Reply, Role, ToolCall};
use crate::providers::Protocol;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub fn request_body(
    options: &RequestOptions<'_>,
    messages: &[Message],
    tools: &[Value],
) -> Result<Value, ModelFailure> {
    let mut input = Vec::new();
    for message in messages {
        require_replayable_metadata(message, Protocol::OpenaiResponses)?;
        if message.role == Role::Assistant {
            if let Some(items) = message
                .metadata_for("openai_responses")
                .and_then(|metadata| metadata.get("items"))
                .and_then(Value::as_array)
            {
                input.extend(items.iter().cloned());
                continue;
            }
            if !message.text().is_empty() {
                input.push(json!({"role":"assistant","content":message.text()}));
            }
            for call in &message.tool_calls {
                input.push(json!({"type":"function_call","call_id":call.id,"name":call.function.name,"arguments":normalized_arguments(&call.function.arguments)?}));
            }
        } else if message.role == Role::Tool {
            let id = message
                .tool_call_id
                .as_deref()
                .ok_or_else(|| failure("function output has no call id"))?;
            input.push(json!({"type":"function_call_output","call_id":id,"output":message.text()}));
        } else {
            input.push(json!({"role":if message.role == Role::System {"system"} else {"user"},"content":message.text()}));
        }
    }
    let mut body = json!({"model":options.model,"input":input,"stream":options.stream,"store":false,"include":["reasoning.encrypted_content"]});
    if options.max_tokens > 0 {
        body["max_output_tokens"] = json!(options.max_tokens);
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(function_specs(tools)?.into_iter().map(|spec|
            json!({"type":"function","name":spec.name,"description":spec.description.unwrap_or_default(),"parameters":spec.parameters})).collect());
    }
    Ok(body)
}

pub fn parse_reply(root: &Value) -> Result<Reply, ModelFailure> {
    if let Some(error) = root.get("error").filter(|error| !error.is_null()) {
        return Err(provider_error(error));
    }
    if root["status"].as_str() != Some("completed") {
        return Err(failure("Responses operation did not complete successfully"));
    }
    let output = root
        .get("output")
        .and_then(Value::as_array)
        .ok_or_else(|| failure("Responses reply has no output items"))?;
    let mut text = String::new();
    let mut calls = Vec::new();
    let mut ids = BTreeSet::new();
    let mut required = false;
    for item in output {
        match item["type"].as_str() {
            Some("message") => {
                let parts = item["content"]
                    .as_array()
                    .ok_or_else(|| failure("Responses message has no content"))?;
                for part in parts {
                    match part["type"].as_str() {
                        Some("output_text") => text.push_str(
                            part["text"]
                                .as_str()
                                .ok_or_else(|| failure("output_text is not text"))?,
                        ),
                        Some("refusal") => text.push_str(
                            part["refusal"]
                                .as_str()
                                .ok_or_else(|| failure("refusal is not text"))?,
                        ),
                        _ => return Err(failure("unsupported Responses message content")),
                    }
                }
            }
            Some("function_call") => {
                if item
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|status| status != "completed")
                {
                    return Err(failure("Responses function call is incomplete"));
                }
                let id = item["call_id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| failure("function call has no call_id"))?;
                if !ids.insert(id) {
                    return Err(failure("duplicate Responses call_id"));
                }
                let name = item["name"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .ok_or_else(|| failure("function call has no name"))?;
                let arguments = item["arguments"]
                    .as_str()
                    .ok_or_else(|| failure("function call has no argument string"))?;
                calls.push(ToolCall {
                    id: id.into(),
                    kind: "function".into(),
                    function: FunctionCall {
                        name: name.into(),
                        arguments: normalized_arguments(arguments)?,
                    },
                });
            }
            Some("reasoning") => required = true,
            _ => {
                return Err(failure(
                    "unsupported Responses output item (hosted tools are not enabled)",
                ))
            }
        }
    }
    let metadata = Some(json!({"openai_responses":{"required":required,"items":output}}));
    Ok(reply(
        (!text.is_empty()).then_some(text),
        calls,
        usage_with_cached(
            root.get("usage"),
            "input_tokens",
            "output_tokens",
            "/input_tokens_details/cached_tokens",
        ),
        metadata,
    ))
}

struct PendingCall {
    id: String,
    name: String,
    arguments: String,
}
#[derive(Default)]
pub struct ResponsesStream {
    text: String,
    calls: BTreeMap<usize, PendingCall>,
    completed: Option<Reply>,
}
impl ResponsesStream {
    pub fn new() -> Self {
        Self::default()
    }
    fn item(
        &mut self,
        index: usize,
        item: &Value,
        sink: &mut dyn FnMut(ModelEvent),
    ) -> Result<(), ModelFailure> {
        if item["type"] != "function_call" {
            return Ok(());
        }
        let id = item["call_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| failure("streamed function call has no call_id"))?;
        let name = item["name"]
            .as_str()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| failure("streamed function call has no name"))?;
        let full = item["arguments"].as_str().unwrap_or("");
        if let Some(existing) = self.calls.get_mut(&index) {
            if existing.id != id || existing.name != name {
                return Err(failure("stream changed a function call identity"));
            }
            if !full.is_empty() {
                let suffix = full
                    .strip_prefix(&existing.arguments)
                    .ok_or_else(|| failure("stream changed accumulated tool arguments"))?;
                if !suffix.is_empty() {
                    sink(ModelEvent::ToolCallDelta {
                        index,
                        id: None,
                        name: None,
                        arguments: suffix.into(),
                    });
                }
                existing.arguments = full.into();
            }
        } else {
            self.calls.insert(
                index,
                PendingCall {
                    id: id.into(),
                    name: name.into(),
                    arguments: full.into(),
                },
            );
            sink(ModelEvent::ToolCallDelta {
                index,
                id: Some(id.into()),
                name: Some(name.into()),
                arguments: full.into(),
            });
        }
        Ok(())
    }
}
impl StreamState for ResponsesStream {
    fn handle(
        &mut self,
        frame: Frame,
        sink: &mut dyn FnMut(ModelEvent),
    ) -> Result<(), ModelFailure> {
        let root: Value = serde_json::from_str(&frame.data)
            .map_err(|_| failure("invalid Responses stream JSON"))?;
        let kind = root["type"]
            .as_str()
            .or(frame.event.as_deref())
            .unwrap_or("");
        if matches!(
            kind,
            "error" | "response.failed" | "response.incomplete" | "response.cancelled"
        ) {
            return Err(provider_error(
                root.get("error")
                    .or_else(|| root.pointer("/response/error"))
                    .unwrap_or(&root),
            ));
        }
        if self.completed.is_some() {
            return Err(failure("Responses events arrived after completion"));
        }
        match kind {
            "response.output_text.delta" | "response.refusal.delta" => {
                let delta = root["delta"]
                    .as_str()
                    .ok_or_else(|| failure("text delta is missing"))?;
                self.text.push_str(delta);
                sink(ModelEvent::TextDelta(delta.into()));
            }
            "response.output_item.added" | "response.output_item.done" => {
                let index = index(&root)?;
                self.item(index, &root["item"], sink)?;
            }
            "response.function_call_arguments.delta" => {
                let index = index(&root)?;
                let call = self
                    .calls
                    .get_mut(&index)
                    .ok_or_else(|| failure("arguments arrived before function call identity"))?;
                let delta = root["delta"]
                    .as_str()
                    .ok_or_else(|| failure("function arguments delta is missing"))?;
                call.arguments.push_str(delta);
                sink(ModelEvent::ToolCallDelta {
                    index,
                    id: None,
                    name: None,
                    arguments: delta.into(),
                });
            }
            "response.completed" => {
                let parsed = parse_reply(
                    root.get("response")
                        .ok_or_else(|| failure("completion event has no response"))?,
                )?;
                for call in self.calls.values() {
                    let final_call = parsed
                        .message
                        .tool_calls
                        .iter()
                        .find(|final_call| {
                            final_call.id == call.id && final_call.function.name == call.name
                        })
                        .ok_or_else(|| {
                            failure("completed reply omitted or changed a streamed tool call")
                        })?;
                    if !final_call.function.arguments.starts_with(&call.arguments)
                        && arguments_object(&call.arguments).ok()
                            != arguments_object(&final_call.function.arguments).ok()
                    {
                        return Err(failure("completed tool arguments do not match the stream"));
                    }
                }
                let final_text = parsed.message.text();
                let suffix = final_text
                    .strip_prefix(&self.text)
                    .ok_or_else(|| failure("completed text does not match streamed text"))?;
                if !suffix.is_empty() {
                    sink(ModelEvent::TextDelta(suffix.into()));
                }
                sink(ModelEvent::Usage(parsed.usage));
                self.completed = Some(parsed);
            }
            // Future telemetry/content bookkeeping is harmless only because the
            // authoritative completed output is parsed against a strict subset.
            value if value.starts_with("response.") => {}
            _ => return Err(failure("unsupported Responses stream event")),
        }
        Ok(())
    }
    fn finish(self: Box<Self>) -> Result<Reply, ModelFailure> {
        self.completed
            .ok_or_else(|| failure("Responses stream ended without response.completed"))
    }
}
fn index(root: &Value) -> Result<usize, ModelFailure> {
    root["output_index"]
        .as_u64()
        .and_then(|index| usize::try_from(index).ok())
        .ok_or_else(|| failure("invalid Responses output_index"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::codecs::{test_support::options, StreamDecoder};
    use serde_json::json;
    fn completed() -> Value {
        json!({"status":"completed","output":[{"type":"reasoning","id":"r","encrypted_content":"opaque-reasoning"},
            {"type":"function_call","id":"fc","call_id":"c1","name":"echo","arguments":"{\"text\":\"hello\"}","status":"completed"}],"usage":{"input_tokens":2,"output_tokens":3}})
    }
    #[test]
    fn stateless_tool_history_preserves_reasoning_and_call_ids() {
        let parsed = parse_reply(&completed()).unwrap();
        let body = request_body(
            &options(Protocol::OpenaiResponses, false),
            &[parsed.message, Message::tool("c1", "echo", "result")],
            &[],
        )
        .unwrap();
        assert_eq!(body["store"], false);
        assert_eq!(body["input"][0]["encrypted_content"], "opaque-reasoning");
        assert_eq!(body["input"][2]["type"], "function_call_output");
        assert_eq!(body["input"][2]["call_id"], "c1");
    }
    #[test]
    fn cached_input_tokens_are_a_subset_of_input_tokens() {
        let mut root = completed();
        root["usage"]["input_tokens_details"] = json!({"cached_tokens": 1});
        let reply = parse_reply(&root).unwrap();
        assert_eq!(reply.usage.prompt_tokens, 2);
        assert_eq!(reply.usage.cached_tokens, 1);
        assert_eq!(reply.usage.uncached_tokens(), 1);
    }
    #[test]
    fn fragmented_stream_emits_deltas_and_uses_the_completed_reply() {
        let final_response = json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"héllo"}]}]});
        let wire = format!(
            "data: {}\n\ndata: {}\n\n",
            json!({"type":"response.output_text.delta","delta":"hé"}),
            json!({"type":"response.completed","response":final_response})
        );
        let mut decoder = StreamDecoder::new(Protocol::OpenaiResponses);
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
        assert_eq!(decoder.finish().unwrap().message.text(), "héllo");
        assert_eq!(text, "héllo");
    }
    #[test]
    fn incomplete_or_broken_function_calls_are_never_executable() {
        let mut root = completed();
        root["status"] = json!("incomplete");
        assert!(parse_reply(&root).is_err());
        root["status"] = json!("completed");
        root["output"][1]["arguments"] = json!("{\"text\":");
        assert!(parse_reply(&root).is_err());
        let mut decoder = StreamDecoder::new(Protocol::OpenaiResponses);
        decoder
            .push(
                b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
                &mut |_| {},
            )
            .unwrap();
        assert!(decoder.finish().is_err());
    }
}

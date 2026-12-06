//! Native generateContent text/function codec (not the Interactions API).
use super::{
    arguments_object, failure, function_specs, provider_error, reply, require_replayable_metadata,
    usage_with_cached, Frame, RequestOptions, StreamState,
};
use crate::model::{FunctionCall, Message, ModelEvent, ModelFailure, Reply, Role, ToolCall, Usage};
use crate::providers::Protocol;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub fn request_body(
    options: &RequestOptions<'_>,
    messages: &[Message],
    tools: &[Value],
) -> Result<Value, ModelFailure> {
    let mut system = Vec::new();
    let mut contents: Vec<Value> = Vec::new();
    let mut pending: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
    for message in messages {
        require_replayable_metadata(message, Protocol::Gemini)?;
        if message.role == Role::System {
            system.push(message.text());
            continue;
        }
        let role = if message.role == Role::Assistant {
            "model"
        } else {
            "user"
        };
        let parts = match message.role {
            Role::Assistant => {
                let parts = if let Some(parts) = message
                    .metadata_for("gemini")
                    .and_then(|metadata| metadata.get("parts"))
                    .and_then(Value::as_array)
                {
                    parts.clone()
                } else {
                    let mut parts = Vec::new();
                    if !message.text().is_empty() {
                        parts.push(json!({"text":message.text()}));
                    }
                    for call in &message.tool_calls {
                        parts.push(json!({"functionCall":{"id":call.id,"name":call.function.name,"args":arguments_object(&call.function.arguments)?}}));
                    }
                    parts
                };
                let functions: Vec<&Value> = parts
                    .iter()
                    .filter_map(|part| part.get("functionCall"))
                    .collect();
                if functions.len() != message.tool_calls.len() {
                    return Err(failure(
                        "Gemini replay metadata does not match tool history",
                    ));
                }
                for (call, function) in message.tool_calls.iter().zip(functions) {
                    let expected_args = arguments_object(&call.function.arguments)?;
                    if function["name"].as_str() != Some(call.function.name.as_str())
                        || function.get("args") != Some(&expected_args)
                    {
                        return Err(failure(
                            "Gemini replay metadata does not match tool arguments",
                        ));
                    }
                    let id = function
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    if pending
                        .insert(call.id.clone(), (call.function.name.clone(), id))
                        .is_some()
                    {
                        return Err(failure("duplicate pending tool call id"));
                    }
                }
                parts
            }
            Role::Tool => {
                let id = message
                    .tool_call_id
                    .as_deref()
                    .ok_or_else(|| failure("tool result has no call id"))?;
                let (name, upstream_id) = pending
                    .remove(id)
                    .ok_or_else(|| failure("Gemini tool result has no preceding call"))?;
                if message
                    .name
                    .as_deref()
                    .is_some_and(|value| value != name.as_str())
                {
                    return Err(failure("tool result name does not match its call"));
                }
                let mut result = json!({"name":name,"response":{"result":message.text()}});
                if let Some(id) = upstream_id {
                    result["id"] = json!(id);
                }
                vec![json!({"functionResponse":result})]
            }
            _ => vec![json!({"text":message.text()})],
        };
        let merge = contents.last().is_some_and(|item| item["role"] == role);
        if merge {
            let last = contents
                .last_mut()
                .ok_or_else(|| failure("invalid Gemini history"))?;
            last["parts"]
                .as_array_mut()
                .ok_or_else(|| failure("invalid Gemini history"))?
                .extend(parts);
        } else {
            contents.push(json!({"role":role,"parts":parts}));
        }
    }
    let mut body = json!({"contents":contents});
    if !system.is_empty() {
        body["systemInstruction"] = json!({"parts":[{"text":system.join("\n")}]});
    }
    if options.max_tokens > 0 {
        body["generationConfig"] = json!({"maxOutputTokens":options.max_tokens});
    }
    if !tools.is_empty() {
        let declarations:Vec<Value> = function_specs(tools)?.into_iter().map(|spec|
            json!({"name":spec.name,"description":spec.description.unwrap_or_default(),"parameters":spec.parameters})).collect();
        body["tools"] = json!([{"functionDeclarations":declarations}]);
    }
    Ok(body)
}

fn candidate(root: &Value) -> Result<&Value, ModelFailure> {
    if let Some(error) = root.get("error").filter(|error| !error.is_null()) {
        return Err(provider_error(error));
    }
    if root.pointer("/promptFeedback/blockReason").is_some() {
        return Err(failure("Gemini blocked the input"));
    }
    let candidates = root
        .get("candidates")
        .and_then(Value::as_array)
        .filter(|items| items.len() == 1)
        .ok_or_else(|| failure("Gemini response must have exactly one candidate"))?;
    Ok(&candidates[0])
}

pub fn parse_reply(root: &Value) -> Result<Reply, ModelFailure> {
    let candidate = candidate(root)?;
    let finish = candidate["finishReason"]
        .as_str()
        .ok_or_else(|| failure("Gemini response has no terminal finishReason"))?;
    if !matches!(finish, "STOP" | "MAX_TOKENS") {
        return Err(failure(
            "Gemini response was blocked or did not finish successfully",
        ));
    }
    let parts = candidate
        .pointer("/content/parts")
        .and_then(Value::as_array)
        .ok_or_else(|| failure("Gemini response has no content parts"))?;
    let mut text = String::new();
    let mut calls = Vec::new();
    let mut ids = BTreeSet::new();
    let mut required = false;
    let mut has_metadata = false;
    for part in parts {
        required |= part.get("thoughtSignature").is_some();
        has_metadata |= part.get("thoughtSignature").is_some() || part.get("thought").is_some();
        if let Some(function) = part.get("functionCall") {
            if function.get("partialArgs").is_some() {
                return Err(failure(
                    "partial Gemini function arguments are not supported",
                ));
            }
            let name = function["name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .ok_or_else(|| failure("Gemini function call has no name"))?;
            let args = function
                .get("args")
                .filter(|args| args.is_object())
                .ok_or_else(|| failure("Gemini function arguments must be a JSON object"))?;
            let id = function["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("gemini_call_{}", calls.len()));
            if !ids.insert(id.clone()) {
                return Err(failure("duplicate Gemini function call id"));
            }
            calls.push(ToolCall {
                id,
                kind: "function".into(),
                function: FunctionCall {
                    name: name.into(),
                    arguments: args.to_string(),
                },
            });
        } else if let Some(piece) = part.get("text").and_then(Value::as_str) {
            if part.get("thought").and_then(Value::as_bool) != Some(true) {
                text.push_str(piece);
            }
        } else {
            return Err(failure("unsupported Gemini content part"));
        }
    }
    if finish == "MAX_TOKENS" && !calls.is_empty() {
        return Err(failure(
            "Gemini tool call was interrupted by the token limit",
        ));
    }
    // Preserve all native parts when signatures exist: order is part of replay.
    let metadata = has_metadata.then(|| json!({"gemini":{"required":required,"parts":parts}}));
    Ok(reply(
        (!text.is_empty()).then_some(text),
        calls,
        usage_with_cached(
            root.get("usageMetadata"),
            "promptTokenCount",
            "candidatesTokenCount",
            "/cachedContentTokenCount",
        ),
        metadata,
    ))
}

#[derive(Default)]
pub struct GenerateContentStream {
    parts: Vec<Value>,
    finish: Option<String>,
    usage: Usage,
    calls: usize,
}
impl GenerateContentStream {
    pub fn new() -> Self {
        Self::default()
    }
}
impl StreamState for GenerateContentStream {
    fn handle(
        &mut self,
        frame: Frame,
        sink: &mut dyn FnMut(ModelEvent),
    ) -> Result<(), ModelFailure> {
        let root: Value =
            serde_json::from_str(&frame.data).map_err(|_| failure("invalid Gemini stream JSON"))?;
        if let Some(usage) = root.get("usageMetadata") {
            self.usage = usage_with_cached(
                Some(usage),
                "promptTokenCount",
                "candidatesTokenCount",
                "/cachedContentTokenCount",
            );
            sink(ModelEvent::Usage(self.usage));
        }
        if root.get("candidates").is_none()
            && root.get("error").is_none()
            && root.get("promptFeedback").is_none()
        {
            return Ok(());
        }
        let item = candidate(&root)?;
        if self.finish.is_some() {
            return Err(failure(
                "Gemini content arrived after its terminal candidate",
            ));
        }
        if let Some(parts) = item.pointer("/content/parts").and_then(Value::as_array) {
            for part in parts {
                if let Some(function) = part.get("functionCall") {
                    let name = function["name"]
                        .as_str()
                        .filter(|name| !name.is_empty())
                        .ok_or_else(|| failure("streamed Gemini call has no name"))?;
                    let args = function
                        .get("args")
                        .filter(|args| args.is_object())
                        .ok_or_else(|| failure("streamed Gemini args are not complete objects"))?;
                    if function.get("partialArgs").is_some() {
                        return Err(failure("partial Gemini arguments are unsupported"));
                    }
                    let id = function["id"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("gemini_call_{}", self.calls));
                    sink(ModelEvent::ToolCallDelta {
                        index: self.calls,
                        id: Some(id),
                        name: Some(name.into()),
                        arguments: args.to_string(),
                    });
                    self.calls += 1;
                } else if let Some(text) = part.get("text").and_then(Value::as_str) {
                    if part.get("thought").and_then(Value::as_bool) != Some(true) {
                        sink(ModelEvent::TextDelta(text.into()));
                    }
                } else {
                    return Err(failure("unsupported streamed Gemini content part"));
                }
                self.parts.push(part.clone());
            }
        }
        if let Some(finish) = item.get("finishReason").and_then(Value::as_str) {
            if !matches!(finish, "STOP" | "MAX_TOKENS") {
                return Err(failure("Gemini stream was blocked or failed"));
            }
            self.finish = Some(finish.into());
        }
        Ok(())
    }
    fn finish(self: Box<Self>) -> Result<Reply, ModelFailure> {
        let finish = self
            .finish
            .ok_or_else(|| failure("Gemini stream ended without a terminal finishReason"))?;
        parse_reply(
            &json!({"candidates":[{"content":{"parts":self.parts},"finishReason":finish}],
            "usageMetadata":{
                "promptTokenCount":self.usage.prompt_tokens,
                "candidatesTokenCount":self.usage.completion_tokens,
                "cachedContentTokenCount":self.usage.cached_tokens
            }}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::codecs::{test_support::options, StreamDecoder};
    use serde_json::json;
    #[test]
    fn signatures_and_function_result_names_survive_a_tool_turn() {
        let root = json!({"candidates":[{"finishReason":"STOP","content":{"parts":[
            {"thought":true,"text":"private reasoning"},{"thoughtSignature":"opaque-signature","functionCall":{"name":"echo","args":{"text":"hello"}}}]}}]});
        let parsed = parse_reply(&root).unwrap();
        let id = parsed.message.tool_calls[0].id.clone();
        let body = request_body(
            &options(Protocol::Gemini, false),
            &[
                Message::system("system"),
                parsed.message,
                Message::tool(id, "echo", "result"),
            ],
            &[],
        )
        .unwrap();
        assert_eq!(
            body["contents"][0]["parts"][1]["thoughtSignature"],
            "opaque-signature"
        );
        assert_eq!(
            body["contents"][1]["parts"][0]["functionResponse"]["name"],
            "echo"
        );
        assert!(body["contents"][1]["parts"][0]["functionResponse"]
            .get("id")
            .is_none());
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "system");
    }
    #[test]
    fn cached_content_tokens_are_a_subset_of_prompt_tokens() {
        let root = json!({
            "candidates": [{"finishReason": "STOP", "content": {"parts": [{"text": "ok"}]}}],
            "usageMetadata": {
                "promptTokenCount": 100,
                "candidatesTokenCount": 4,
                "cachedContentTokenCount": 80
            }
        });
        let reply = parse_reply(&root).unwrap();
        assert_eq!(reply.usage.prompt_tokens, 100);
        assert_eq!(reply.usage.cached_tokens, 80);
        assert_eq!(reply.usage.uncached_tokens(), 20);
    }
    #[test]
    fn streamed_cached_content_tokens_survive_the_terminal_reply() {
        let event = json!({
            "candidates": [{"content": {"parts": [{"text": "ok"}]}, "finishReason": "STOP"}],
            "usageMetadata": {
                "promptTokenCount": 100,
                "candidatesTokenCount": 4,
                "cachedContentTokenCount": 80
            }
        });
        let mut decoder = StreamDecoder::new(Protocol::Gemini);
        decoder
            .push(format!("data: {event}").as_bytes(), &mut |_| {})
            .unwrap();
        let usage = decoder.finish().unwrap().usage;
        assert_eq!(usage.prompt_tokens, 100);
        assert_eq!(usage.cached_tokens, 80);
        assert_eq!(usage.uncached_tokens(), 20);
    }
    #[test]
    fn fragmented_utf8_and_eof_terminal_events_reach_the_sink() {
        let event = json!({"candidates":[{"content":{"parts":[{"text":"héllo 世界"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":2,"candidatesTokenCount":3}});
        let wire = format!("data: {event}");
        let mut decoder = StreamDecoder::new(Protocol::Gemini);
        let mut text = String::new();
        for byte in wire.as_bytes() {
            decoder.push(&[*byte], &mut |_| {}).unwrap();
        }
        let parsed = decoder
            .finish_with_sink(&mut |event| {
                if let ModelEvent::TextDelta(part) = event {
                    text.push_str(&part)
                }
            })
            .unwrap();
        assert_eq!(text, "héllo 世界");
        assert_eq!(parsed.usage.completion_tokens, 3);
    }
    #[test]
    fn safety_blocks_and_truncated_tools_never_become_replies() {
        assert!(parse_reply(&json!({"promptFeedback":{"blockReason":"SAFETY"}})).is_err());
        assert!(parse_reply(&json!({"candidates":[{"finishReason":"MAX_TOKENS","content":{"parts":[{"functionCall":{"name":"echo","args":{}}}]}}]})).is_err());
        let mut decoder = StreamDecoder::new(Protocol::Gemini);
        decoder
            .push(
                b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"partial\"}]}}]}\n\n",
                &mut |_| {},
            )
            .unwrap();
        assert!(decoder.finish().is_err());
    }
}

use super::{network_failure, parse_json, provider_error, response_text, sse};
use crate::config::AgentConfig;
use crate::model::{FunctionCall, Message, ModelClient, ModelCompletion, ModelContext, ModelFailure, ModelFailureKind, Reply, Role, ToolCall, Usage};
use crate::network::{Method, NetworkRequest};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::time::Duration;

/// Google Gemini `generateContent` / `streamGenerateContent` adapter.
pub struct GeminiClient {
    endpoint: String,
    api_key: Option<String>,
    model: String,
    network_module: String,
    timeout: Duration,
    max_output_tokens: Option<usize>,
    stream_response: bool,
}

impl GeminiClient {
    pub fn new(
        base_url: &str,
        api_key: Option<String>,
        model: impl Into<String>,
        network_module: impl Into<String>,
        timeout: Duration,
        max_output_tokens: Option<usize>,
        stream_response: bool,
    ) -> Result<Self, String> {
        if timeout.is_zero() {
            return Err("provider timeout must be nonzero".into());
        }
        let model = model.into();
        if model.is_empty() || !model.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')) {
            return Err("invalid Gemini model name".into());
        }
        let mut base = NetworkRequest::new(Method::POST, base_url)
            .map_err(|_| "invalid Gemini base URL")?.url;
        let path = base.path().trim_end_matches('/');
        let suffix = format!("/models/{model}:generateContent");
        let stream_suffix = format!("/models/{model}:streamGenerateContent");
        let full_path = if path.ends_with(&suffix) || path.ends_with(&stream_suffix) {
            path.to_owned()
        } else {
            format!("{path}{}", if stream_response { stream_suffix.as_str() } else { suffix.as_str() })
        };
        base.set_path(&full_path);
        if stream_response {
            base.query_pairs_mut().append_pair("alt", "sse");
        }
        Ok(Self {
            endpoint: base.to_string(),
            api_key,
            model,
            network_module: network_module.into(),
            timeout,
            max_output_tokens,
            stream_response,
        })
    }

    fn perform(
        &self,
        messages: &[Message],
        tools: &[Value],
        context: &ModelContext<'_>,
        sink: &mut dyn FnMut(&str) -> std::io::Result<()>,
    ) -> Result<ModelCompletion, ModelFailure> {
        let network = context.network.ok_or_else(|| ModelFailure::new(ModelFailureKind::Fatal, "model network context is missing"))?;
        let module = network.agent_module(&self.network_module).map_err(network_failure)?;
        let body = gemini_request(messages, tools, self.max_output_tokens)?;
        let mut request = NetworkRequest::new(Method::POST, &self.endpoint)
            .and_then(|request| request.json(&body)).map_err(network_failure)?;
        if let Some(key) = &self.api_key {
            request = request.header("x-goog-api-key", key).map_err(network_failure)?;
        }
        request.timeout = Some(self.timeout);
        if self.stream_response {
            request = request.header("accept", "text/event-stream").map_err(network_failure)?;
            let response = module.open_stream(request, context.cancellation).map_err(network_failure)?;
            decode_gemini_stream(response, sink)
        } else {
            let response = module.execute(request, context.cancellation).map_err(network_failure)?;
            let (body, retries) = response_text(response)?;
            let root = parse_json(&body)?;
            decode_gemini_reply(&root).map(|reply| ModelCompletion { reply, retries })
        }
    }
}

impl ModelClient for GeminiClient {
    fn manages_network_retries(&self) -> bool { true }

    fn complete_with_context(
        &self, messages: &[Message], tools: &[Value], _: &AgentConfig, context: &ModelContext<'_>,
    ) -> Result<ModelCompletion, ModelFailure> {
        self.perform(messages, tools, context, &mut |_| Ok(()))
    }

    fn complete_with_deltas(
        &self, messages: &[Message], tools: &[Value], _: &AgentConfig, context: &ModelContext<'_>, on_delta: &mut dyn FnMut(&str) -> std::io::Result<()>,
    ) -> Result<ModelCompletion, ModelFailure> {
        self.perform(messages, tools, context, on_delta)
    }

    fn complete(&self, messages: &[Message], tools: &[Value], config: &AgentConfig) -> Result<Reply, ModelFailure> {
        let network = crate::network::NetworkClient::new(config.network.clone()).map_err(network_failure)?;
        let cancellation = crate::tool::CancellationToken::default();
        self.complete_with_context(messages, tools, config, &ModelContext { network:Some(&network), cancellation:&cancellation }).map(|completion| completion.reply)
    }
}

fn gemini_request(messages: &[Message], tools: &[Value], max_output_tokens: Option<usize>) -> Result<Value, ModelFailure> {
    let mut system_parts = Vec::new();
    let mut contents = Vec::new();
    for message in messages {
        match message.role {
            Role::System => if let Some(text) = message.content.as_deref().filter(|text| !text.is_empty()) { system_parts.push(json!({"text":text})); },
            Role::User => contents.push(json!({"role":"user", "parts":[{"text":message.content.as_deref().unwrap_or("")}]})),
            Role::Assistant => {
                let mut parts = Vec::new();
                if let Some(text) = message.content.as_deref().filter(|text| !text.is_empty()) { parts.push(json!({"text":text})); }
                for call in &message.tool_calls {
                    let args = call.parsed_arguments().map_err(|_| ModelFailure::new(ModelFailureKind::Fatal, "invalid tool arguments in conversation"))?;
                    parts.push(json!({"functionCall":{"id":call.id,"name":call.function.name,"args":args}}));
                }
                if !parts.is_empty() { contents.push(json!({"role":"model","parts":parts})); }
            }
            Role::Tool => {
                let name = message.name.as_deref().ok_or_else(|| ModelFailure::new(ModelFailureKind::Fatal, "tool result is missing its name"))?;
                contents.push(json!({"role":"user", "parts":[{"functionResponse":{"name":name,"response":{"result":message.content.as_deref().unwrap_or("")}}}]}));
            }
        }
    }
    let mut body = Map::new();
    body.insert("contents".into(), Value::Array(contents));
    if !system_parts.is_empty() { body.insert("systemInstruction".into(), json!({"parts":system_parts})); }
    let function_declarations: Vec<_> = tools.iter().filter_map(|schema| {
        let function = schema.get("function")?;
        let parameters = function.get("parameters").cloned().unwrap_or_else(|| json!({"type":"object"}));
        Some(json!({"name":function.get("name")?,"description":function.get("description").cloned().unwrap_or(Value::Null),"parameters":gemini_schema(&parameters)}))
    }).collect();
    if !function_declarations.is_empty() { body.insert("tools".into(), json!([{"functionDeclarations":function_declarations}])); }
    if let Some(max) = max_output_tokens { body.insert("generationConfig".into(), json!({"maxOutputTokens":max})); }
    Ok(Value::Object(body))
}

fn gemini_schema(value: &Value) -> Value {
    match value {
        Value::Object(source) => {
            let mut target = Map::new();
            for (key, value) in source {
                let mapped = match key.as_str() {
                    "type" => "type",
                    "description" => "description",
                    "enum" => "enum",
                    "properties" => "properties",
                    "required" => "required",
                    "items" => "items",
                    "nullable" => "nullable",
                    _ => continue,
                };
                if key == "properties" {
                    if let Some(properties) = value.as_object() {
                        let converted = properties.iter().map(|(name, schema)| (name.clone(), gemini_schema(schema))).collect();
                        target.insert(mapped.into(), Value::Object(converted));
                    }
                } else if key == "items" {
                    target.insert(mapped.into(), gemini_schema(value));
                } else {
                    target.insert(mapped.into(), value.clone());
                }
            }
            Value::Object(target)
        }
        _ => value.clone(),
    }
}

fn decode_gemini_reply(root: &Value) -> Result<Reply, ModelFailure> {
    if let Some(error) = root.get("error") { return Err(provider_error(error)); }
    let candidate = root.pointer("/candidates/0").ok_or_else(|| ModelFailure::new(ModelFailureKind::Fatal, "invalid Gemini response"))?;
    let parts = candidate.pointer("/content/parts").and_then(Value::as_array).ok_or_else(|| ModelFailure::new(ModelFailureKind::Fatal, "invalid Gemini response"))?;
    let mut text = String::new();
    let mut calls = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        if let Some(fragment) = part.get("text").and_then(Value::as_str) { text.push_str(fragment); }
        if let Some(function) = part.get("functionCall") {
            calls.push(gemini_tool(function, index)?);
        }
    }
    let usage = root.get("usageMetadata").map_or_else(Usage::default, |usage| Usage {
        prompt_tokens: usage.get("promptTokenCount").and_then(Value::as_u64).unwrap_or(0) as usize,
        completion_tokens: usage.get("candidatesTokenCount").and_then(Value::as_u64).unwrap_or(0) as usize,
    });
    Ok(Reply { message:Message::assistant_calls((!text.is_empty()).then_some(text), calls), usage })
}

fn gemini_tool(function: &Value, index: usize) -> Result<ToolCall, ModelFailure> {
    let name = function.get("name").and_then(Value::as_str).ok_or_else(invalid_reply)?;
    let args = function.get("args").cloned().unwrap_or_else(|| json!({}));
    if !args.is_object() { return Err(invalid_reply()); }
    let id = function.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("gemini-call-{index}"));
    Ok(ToolCall {id, kind:"function".into(), function:FunctionCall {name:name.into(), arguments:args.to_string()}})
}

#[derive(Default)]
struct StreamState { text:String, calls:BTreeMap<String, ToolCall>, usage:Usage, saw_candidate:bool, finished:bool }

fn decode_gemini_stream(response: crate::network::NetworkStreamResponse, sink: &mut dyn FnMut(&str) -> std::io::Result<()>) -> Result<ModelCompletion, ModelFailure> {
    let mut state = StreamState::default();
    let mut on_event = |_:Option<&str>, data:&str| -> Result<(),String> {
        let root:Value = serde_json::from_str(data).map_err(|_|"invalid event")?;
        if let Some(error) = root.get("error") { return Err("provider error".into()); }
        if let Some(usage) = root.get("usageMetadata") {
            state.usage.prompt_tokens = usage.get("promptTokenCount").and_then(Value::as_u64).unwrap_or(state.usage.prompt_tokens as u64) as usize;
            state.usage.completion_tokens = usage.get("candidatesTokenCount").and_then(Value::as_u64).unwrap_or(state.usage.completion_tokens as u64) as usize;
        }
        let Some(candidate) = root.pointer("/candidates/0") else { return Ok(()); };
        state.saw_candidate = true;
        if let Some(parts) = candidate.pointer("/content/parts").and_then(Value::as_array) {
            for (index, part) in parts.iter().enumerate() {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    state.text.push_str(text);
                    sink(text).map_err(|_|"text sink failed")?;
                }
                if let Some(function) = part.get("functionCall") {
                    let call = gemini_tool(function, index).map_err(|_|"invalid function call")?;
                    let key = call.id.clone();
                    state.calls.insert(key, call);
                }
            }
        }
        if candidate.get("finishReason").and_then(Value::as_str).is_some() { state.finished = true; }
        Ok(())
    };
    let retries = sse::read_stream(response, &mut on_event)?;
    drop(on_event);
    if !state.saw_candidate || !state.finished {
        let kind = if state.text.is_empty() { ModelFailureKind::Transient } else { ModelFailureKind::Fatal };
        return Err(ModelFailure::new(kind, "Gemini stream ended before completion").with_retries(retries));
    }
    Ok(ModelCompletion {
        reply:Reply {message:Message::assistant_calls((!state.text.is_empty()).then_some(state.text), state.calls.into_values().collect()), usage:state.usage},
        retries,
    })
}

fn invalid_reply() -> ModelFailure { ModelFailure::new(ModelFailureKind::Fatal, "invalid Gemini response") }

use super::{network_failure, parse_json, provider_error, response_text, sse};
use crate::config::AgentConfig;
use crate::model::{
    FunctionCall, Message, ModelClient, ModelCompletion, ModelContext, ModelFailure,
    ModelFailureKind, Reply, Role, ToolCall, Usage,
};
use crate::network::{Method, NetworkRequest};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;

/// Anthropic Messages API adapter. It normalizes text, tool use, and usage into the shared
/// `Reply` model while preserving the provider's native SSE streaming protocol.
pub struct AnthropicClient {
    endpoint: String,
    api_key: Option<String>,
    model: String,
    network_module: String,
    timeout: Duration,
    max_tokens: usize,
    stream_response: bool,
}

impl AnthropicClient {
    pub fn new(
        base_url: &str,
        api_key: Option<String>,
        model: impl Into<String>,
        network_module: impl Into<String>,
        timeout: Duration,
        max_tokens: usize,
        stream_response: bool,
    ) -> Result<Self, String> {
        if timeout.is_zero() || max_tokens == 0 {
            return Err("provider timeout and max_tokens must be nonzero".into());
        }
        let mut url = NetworkRequest::new(Method::POST, base_url)
            .map_err(|_| "invalid Anthropic base URL")?
            .url;
        let path = url.path().trim_end_matches('/');
        if !path.ends_with("/v1/messages") {
            url.set_path(&format!("{path}/v1/messages"));
        }
        Ok(Self {
            endpoint: url.to_string(),
            api_key,
            model: model.into(),
            network_module: network_module.into(),
            timeout,
            max_tokens,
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
        let network = context.network.ok_or_else(|| {
            ModelFailure::new(ModelFailureKind::Fatal, "model network context is missing")
        })?;
        let module = network
            .agent_module(&self.network_module)
            .map_err(network_failure)?;
        let request_body = anthropic_request(&self.model, self.max_tokens, messages, tools, self.stream_response)?;
        let mut request = NetworkRequest::new(Method::POST, &self.endpoint)
            .and_then(|request| request.json(&request_body))
            .map_err(network_failure)?
            .header("anthropic-version", "2023-06-01")
            .map_err(network_failure)?;
        if let Some(key) = &self.api_key {
            request = request
                .header("x-api-key", key)
                .map_err(network_failure)?;
        }
        request.timeout = Some(self.timeout);
        if self.stream_response {
            let request = request
                .header("accept", "text/event-stream")
                .map_err(network_failure)?;
            let response = module
                .open_stream(request, context.cancellation)
                .map_err(network_failure)?;
            decode_anthropic_stream(response, sink)
        } else {
            let response = module
                .execute(request, context.cancellation)
                .map_err(network_failure)?;
            let (body, retries) = response_text(response)?;
            let root = parse_json(&body)?;
            decode_anthropic_reply(&root).map(|reply| ModelCompletion { reply, retries })
        }
    }
}

impl ModelClient for AnthropicClient {
    fn manages_network_retries(&self) -> bool {
        true
    }

    fn complete_with_context(
        &self,
        messages: &[Message],
        tools: &[Value],
        _: &AgentConfig,
        context: &ModelContext<'_>,
    ) -> Result<ModelCompletion, ModelFailure> {
        self.perform(messages, tools, context, &mut |_| Ok(()))
    }

    fn complete_with_deltas(
        &self,
        messages: &[Message],
        tools: &[Value],
        _: &AgentConfig,
        context: &ModelContext<'_>,
        on_delta: &mut dyn FnMut(&str) -> std::io::Result<()>,
    ) -> Result<ModelCompletion, ModelFailure> {
        self.perform(messages, tools, context, on_delta)
    }

    fn complete(
        &self,
        messages: &[Message],
        tools: &[Value],
        config: &AgentConfig,
    ) -> Result<Reply, ModelFailure> {
        let network = crate::network::NetworkClient::new(config.network.clone()).map_err(network_failure)?;
        let cancellation = crate::tool::CancellationToken::default();
        self.complete_with_context(messages, tools, config, &ModelContext {
            network: Some(&network),
            cancellation: &cancellation,
        }).map(|completion| completion.reply)
    }
}

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    max_tokens: usize,
    messages: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<Value>,
    stream: bool,
}

fn anthropic_request(
    model: &str,
    max_tokens: usize,
    messages: &[Message],
    tools: &[Value],
    stream: bool,
) -> Result<Request<'_>, ModelFailure> {
    let mut system = Vec::new();
    let mut converted = Vec::new();
    for message in messages {
        match message.role {
            Role::System => {
                if let Some(text) = message.content.as_deref().filter(|text| !text.is_empty()) {
                    system.push(text.to_owned());
                }
            }
            Role::User => converted.push(json!({"role":"user", "content": message.content.as_deref().unwrap_or("")})),
            Role::Assistant => {
                let mut content = Vec::new();
                if let Some(text) = message.content.as_deref().filter(|text| !text.is_empty()) {
                    content.push(json!({"type":"text", "text":text}));
                }
                for call in &message.tool_calls {
                    let input = call.parsed_arguments().map_err(|_| {
                        ModelFailure::new(ModelFailureKind::Fatal, "invalid tool arguments in conversation")
                    })?;
                    content.push(json!({
                        "type":"tool_use", "id":call.id,
                        "name":call.function.name, "input":input
                    }));
                }
                if !content.is_empty() {
                    converted.push(json!({"role":"assistant", "content":content}));
                }
            }
            Role::Tool => {
                let call_id = message.tool_call_id.as_deref().ok_or_else(|| {
                    ModelFailure::new(ModelFailureKind::Fatal, "tool result is missing its call ID")
                })?;
                converted.push(json!({"role":"user", "content":[{
                    "type":"tool_result", "tool_use_id":call_id,
                    "content":message.content.as_deref().unwrap_or("")
                }]}));
            }
        }
    }
    let tools = tools.iter().filter_map(|schema| {
        let function = schema.get("function")?;
        Some(json!({
            "name":function.get("name")?,
            "description":function.get("description").cloned().unwrap_or(Value::Null),
            "input_schema":function.get("parameters").cloned().unwrap_or_else(|| json!({"type":"object"}))
        }))
    }).collect();
    Ok(Request {
        model,
        max_tokens,
        messages: converted,
        system: (!system.is_empty()).then(|| system.join("\n\n")),
        tools,
        stream,
    })
}

fn decode_anthropic_reply(root: &Value) -> Result<Reply, ModelFailure> {
    if let Some(error) = root.get("error") {
        return Err(provider_error(error));
    }
    let blocks = root
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| ModelFailure::new(ModelFailureKind::Fatal, "invalid Anthropic response"))?;
    let mut text = String::new();
    let mut calls = Vec::new();
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => text.push_str(block.get("text").and_then(Value::as_str).unwrap_or_default()),
            Some("tool_use") => {
                let id = block.get("id").and_then(Value::as_str).ok_or_else(invalid_reply)?;
                let name = block.get("name").and_then(Value::as_str).ok_or_else(invalid_reply)?;
                let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                if !input.is_object() { return Err(invalid_reply()); }
                calls.push(ToolCall { id:id.into(), kind:"function".into(), function:FunctionCall {name:name.into(), arguments:input.to_string()} });
            }
            Some(_) | None => {}
        }
    }
    let usage = root.get("usage").map_or_else(Usage::default, |usage| Usage {
        prompt_tokens: usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0) as usize,
        completion_tokens: usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0) as usize,
    });
    let content = (!text.is_empty()).then_some(text);
    Ok(Reply { message:Message::assistant_calls(content, calls), usage })
}

#[derive(Default)]
struct StreamState {
    text: String,
    usage: Usage,
    tools: BTreeMap<usize, PendingTool>,
    saw_start: bool,
    stopped: bool,
}

#[derive(Default)]
struct PendingTool { id:String, name:String, arguments:String }

fn decode_anthropic_stream(
    response: crate::network::NetworkStreamResponse,
    sink: &mut dyn FnMut(&str) -> std::io::Result<()>,
) -> Result<ModelCompletion, ModelFailure> {
    let retries = response.attempts.saturating_sub(1);
    let mut state = StreamState::default();
    let mut on_event = |event: Option<&str>, data: &str| -> Result<(), String> {
        let root: Value = serde_json::from_str(data).map_err(|_| "invalid event")?;
        if event == Some("error") || root.get("type").and_then(Value::as_str) == Some("error") {
            return Err("provider error".into());
        }
        let kind = root.get("type").and_then(Value::as_str).or(event).unwrap_or_default();
        match kind {
            "message_start" => {
                state.saw_start = true;
                if let Some(usage) = root.pointer("/message/usage") {
                    state.usage.prompt_tokens = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0) as usize;
                }
            }
            "content_block_start" => {
                let index = root.get("index").and_then(Value::as_u64).unwrap_or(u64::MAX) as usize;
                if let Some(block) = root.get("content_block").filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_use")) {
                    let id = block.get("id").and_then(Value::as_str).ok_or("invalid tool block")?.to_owned();
                    let name = block.get("name").and_then(Value::as_str).ok_or("invalid tool block")?.to_owned();
                    state.tools.insert(index, PendingTool {id, name, arguments:String::new()});
                }
                if block_is_text(root.get("content_block")) {
                    if let Some(text) = root.pointer("/content_block/text").and_then(Value::as_str) {
                        state.text.push_str(text);
                        sink(text).map_err(|_| "text sink failed")?;
                    }
                }
            }
            "content_block_delta" => {
                let index = root.get("index").and_then(Value::as_u64).unwrap_or(u64::MAX) as usize;
                if let Some(delta) = root.get("delta") {
                    match delta.get("type").and_then(Value::as_str) {
                        Some("text_delta") => if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            state.text.push_str(text);
                            sink(text).map_err(|_| "text sink failed")?;
                        },
                        Some("input_json_delta") => if let Some(partial) = delta.get("partial_json").and_then(Value::as_str) {
                            state.tools.get_mut(&index).ok_or("tool delta without start")?.arguments.push_str(partial);
                        },
                        _ => {}
                    }
                }
            }
            "message_delta" => {
                if let Some(usage) = root.get("usage") {
                    state.usage.completion_tokens = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(state.usage.completion_tokens as u64) as usize;
                }
            }
            "message_stop" => state.stopped = true,
            "ping" | "content_block_stop" => {},
            _ => {}
        }
        Ok(())
    };
    let stream_retries = sse::read_stream(response, &mut on_event)?;
    drop(on_event);
    if !state.saw_start || !state.stopped {
        return Err(ModelFailure::new(ModelFailureKind::Transient, "Anthropic stream ended before completion").with_retries(stream_retries));
    }
    let mut calls = Vec::new();
    for (_, tool) in state.tools {
        let args: Value = serde_json::from_str(&tool.arguments).map_err(|_| invalid_reply())?;
        if !args.is_object() { return Err(invalid_reply()); }
        calls.push(ToolCall {id:tool.id, kind:"function".into(), function:FunctionCall {name:tool.name, arguments:args.to_string()}});
    }
    Ok(ModelCompletion {
        reply:Reply {message:Message::assistant_calls((!state.text.is_empty()).then_some(state.text), calls), usage:state.usage},
        retries:retries.max(stream_retries),
    })
}

fn block_is_text(block: Option<&Value>) -> bool {
    block.and_then(|block| block.get("type")).and_then(Value::as_str) == Some("text")
}

fn invalid_reply() -> ModelFailure {
    ModelFailure::new(ModelFailureKind::Fatal, "invalid Anthropic response")
}

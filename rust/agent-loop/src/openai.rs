use crate::config::AgentConfig;
use crate::model::{
    FunctionCall, Message, ModelClient, ModelFailure, ModelFailureKind, Reply, Role, ToolCall,
    Usage,
};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::time::Duration;

pub struct OpenAiCompatibleClient {
    endpoint: String,
    api_key: Option<String>,
    model: Option<String>,
    client: Client,
}
impl OpenAiCompatibleClient {
    pub fn new(
        base_url: &str,
        api_key: Option<String>,
        model: Option<String>,
        timeout: Duration,
    ) -> Result<Self, String> {
        let base = base_url.trim_end_matches('/');
        let endpoint = if base.ends_with("/chat/completions") {
            base.to_string()
        } else {
            format!("{base}/chat/completions")
        };
        let client = Client::builder()
            .connect_timeout(timeout.min(Duration::from_secs(20)))
            .timeout(timeout)
            .build()
            .map_err(|error| format!("failed to configure HTTP client: {error}"))?;
        Ok(Self {
            endpoint,
            api_key,
            model,
            client,
        })
    }
}
impl ModelClient for OpenAiCompatibleClient {
    fn complete(
        &self,
        messages: &[Message],
        tools: &[Value],
        config: &AgentConfig,
    ) -> Result<Reply, ModelFailure> {
        let model = self.model.as_deref().unwrap_or(&config.model);
        let mut body = json!({"model": model, "messages": messages, "stream": false});
        if !tools.is_empty() {
            body["tools"] = json!(tools);
            body["tool_choice"] = json!("auto");
        }
        let mut request = self.client.post(&self.endpoint).json(&body);
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = request.send().map_err(|error| {
            ModelFailure::new(
                ModelFailureKind::Transient,
                format!("HTTP request failed: {error}"),
            )
        })?;
        let status = response.status();
        let text = response.text().map_err(|error| {
            ModelFailure::new(
                ModelFailureKind::Transient,
                format!("failed to read response body: {error}"),
            )
        })?;
        if !status.is_success() {
            let kind = if status.as_u16() == 401 || status.as_u16() == 403 || status.as_u16() == 404
            {
                ModelFailureKind::Fatal
            } else if status.as_u16() == 429 {
                ModelFailureKind::RateLimit
            } else if looks_like_context_overflow(&text) {
                ModelFailureKind::ContextOverflow
            } else {
                ModelFailureKind::Transient
            };
            return Err(ModelFailure::new(
                kind,
                format!("HTTP {}: {}", status.as_u16(), abbreviate(&text, 500)),
            ));
        }
        parse_reply(&text).map_err(|error| {
            ModelFailure::new(
                ModelFailureKind::Transient,
                format!("invalid model response: {error}"),
            )
        })
    }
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
fn abbreviate(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let body: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{body}…")
    } else {
        body
    }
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

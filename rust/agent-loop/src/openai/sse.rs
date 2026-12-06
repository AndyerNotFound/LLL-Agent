use crate::model::{FunctionCall, Message, Reply, ToolCall, Usage};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{btree_map::Entry, BTreeMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StreamError {
    Invalid,
    Interrupted,
    Provider,
    ContextOverflow,
    Sink,
}

impl StreamError {
    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Invalid => "invalid model event stream",
            Self::Interrupted => "model event stream ended before completion",
            Self::Provider | Self::ContextOverflow => "model event stream returned an error",
            Self::Sink => "model text sink failed",
        }
    }
}

#[derive(Default)]
pub(super) struct Decoder {
    line: Vec<u8>,
    data: String,
    has_data: bool,
    error_event: bool,
    after_cr: bool,
    saw_line: bool,
    saw_choice: bool,
    done: bool,
    finish_reason: Option<String>,
    text: Option<String>,
    tools: BTreeMap<usize, ToolDelta>,
    usage: Usage,
}

type DeltaSink<'a> = dyn FnMut(&str) -> std::io::Result<()> + 'a;

impl Decoder {
    /// Returns true as soon as the provider sends its terminal marker.
    pub(super) fn push(
        &mut self,
        bytes: &[u8],
        sink: &mut DeltaSink<'_>,
    ) -> Result<bool, StreamError> {
        for &byte in bytes {
            if self.done {
                break;
            }
            if std::mem::take(&mut self.after_cr) && byte == b'\n' {
                continue;
            }
            if byte == b'\r' || byte == b'\n' {
                self.after_cr = byte == b'\r';
                self.read_line(sink)?;
            } else {
                self.line.push(byte);
            }
        }
        Ok(self.done)
    }

    pub(super) fn finish(mut self, sink: &mut DeltaSink<'_>) -> Result<Reply, StreamError> {
        if !self.done {
            if !self.line.is_empty() {
                self.read_line(sink)?;
            }
            self.emit_event(sink)?;
        }
        if !self.saw_choice || (!self.done && self.finish_reason.is_none()) {
            return Err(StreamError::Interrupted);
        }
        if !self.tools.is_empty()
            && self
                .finish_reason
                .as_deref()
                .is_some_and(|reason| reason != "tool_calls")
        {
            return Err(StreamError::Invalid);
        }
        if self.tools.is_empty() && self.finish_reason.as_deref() == Some("tool_calls") {
            return Err(StreamError::Invalid);
        }
        let calls = self
            .tools
            .into_values()
            .map(ToolDelta::finish)
            .collect::<Result<Vec<_>, _>>()?;
        let mut ids = std::collections::BTreeSet::new();
        if !calls.iter().all(|call| ids.insert(&call.id)) {
            return Err(StreamError::Invalid);
        }
        Ok(Reply {
            message: Message::assistant_calls(self.text, calls),
            usage: self.usage,
        })
    }

    pub(super) fn has_text(&self) -> bool {
        self.text.as_ref().is_some_and(|text| !text.is_empty())
    }

    fn read_line(&mut self, sink: &mut DeltaSink<'_>) -> Result<(), StreamError> {
        let line = std::str::from_utf8(&self.line).map_err(|_| StreamError::Invalid)?;
        let line = if std::mem::replace(&mut self.saw_line, true) {
            line
        } else {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        };
        if line.is_empty() {
            self.line.clear();
            return self.emit_event(sink);
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "data" => {
                if self.has_data {
                    self.data.push('\n');
                }
                self.has_data = true;
                self.data.push_str(value);
            }
            "event" => self.error_event = value == "error",
            _ => {}
        }
        self.line.clear();
        Ok(())
    }

    fn emit_event(&mut self, sink: &mut DeltaSink<'_>) -> Result<(), StreamError> {
        let is_error = std::mem::take(&mut self.error_event);
        if !std::mem::take(&mut self.has_data) {
            return Ok(());
        }
        let result = self.decode_event(is_error, sink);
        self.data.clear();
        result
    }

    fn decode_event(
        &mut self,
        is_error: bool,
        sink: &mut DeltaSink<'_>,
    ) -> Result<(), StreamError> {
        let data = self.data.trim();
        if is_error {
            let context_limit = serde_json::from_str::<Value>(data)
                .ok()
                .is_some_and(|root| super::provider_context_overflow(&root));
            return Err(self.provider_error(context_limit));
        }
        if data.is_empty() {
            return Ok(());
        }
        if data == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let event: Event = serde_json::from_str(data).map_err(|_| StreamError::Invalid)?;
        if let Some(error) = event.error {
            return Err(self.provider_error(super::provider_context_overflow(&error)));
        }
        let choices = event.choices.ok_or(StreamError::Invalid)?;
        if let Some(usage) = event.usage {
            self.usage.prompt_tokens = usage.prompt_tokens.unwrap_or(self.usage.prompt_tokens);
            self.usage.completion_tokens = usage
                .completion_tokens
                .unwrap_or(self.usage.completion_tokens);
            if let Some(cached) = usage
                .prompt_tokens_details
                .and_then(|details| details.cached_tokens)
            {
                self.usage.cached_tokens = cached;
            }
        }
        let mut choices = choices.into_iter().filter(|choice| choice.index == 0);
        let Some(choice) = choices.next() else {
            return Ok(());
        };
        if choices.next().is_some() || self.finish_reason.is_some() {
            return Err(StreamError::Invalid);
        }
        let delta = choice.delta.unwrap_or_default();
        self.saw_choice = true;
        for tool in delta.tool_calls.unwrap_or_default() {
            match self.tools.entry(tool.index) {
                Entry::Occupied(mut slot) => slot.get_mut().merge(tool)?,
                Entry::Vacant(slot) => {
                    let mut call = ToolDelta::default();
                    call.merge(tool)?;
                    slot.insert(call);
                }
            }
        }
        if let Some(text) = delta.content {
            self.text.get_or_insert_with(String::new).push_str(&text);
            if !text.is_empty() {
                sink(&text).map_err(|_| StreamError::Sink)?;
            }
        }
        if let Some(reason) = choice.finish_reason {
            if reason.is_empty() {
                return Err(StreamError::Invalid);
            }
            self.finish_reason = Some(reason);
        }
        Ok(())
    }

    fn provider_error(&self, context_limit: bool) -> StreamError {
        if context_limit && !self.has_text() {
            StreamError::ContextOverflow
        } else {
            StreamError::Provider
        }
    }
}

#[derive(Deserialize)]
struct Event {
    choices: Option<Vec<Choice>>,
    usage: Option<StreamUsage>,
    error: Option<Value>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    index: usize,
    delta: Option<Delta>,
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct Delta {
    content: Option<String>,
    tool_calls: Option<Vec<ToolFragment>>,
}

#[derive(Deserialize)]
struct StreamUsage {
    prompt_tokens: Option<usize>,
    completion_tokens: Option<usize>,
    #[serde(default)]
    prompt_tokens_details: Option<PromptTokensDetails>,
}

#[derive(Deserialize)]
struct PromptTokensDetails {
    cached_tokens: Option<usize>,
}

#[derive(Deserialize)]
struct ToolFragment {
    index: usize,
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Option<FunctionFragment>,
}

#[derive(Deserialize)]
struct FunctionFragment {
    name: Option<String>,
    arguments: Option<Value>,
}

#[derive(Default)]
struct ToolDelta {
    id: String,
    name: String,
    arguments: String,
}

impl ToolDelta {
    fn merge(&mut self, fragment: ToolFragment) -> Result<(), StreamError> {
        if fragment
            .kind
            .as_deref()
            .is_some_and(|kind| kind != "function")
        {
            return Err(StreamError::Invalid);
        }
        if let Some(id) = fragment.id.filter(|id| !id.is_empty()) {
            if !self.id.is_empty() && self.id != id {
                return Err(StreamError::Invalid);
            }
            self.id = id;
        }
        if let Some(function) = fragment.function {
            if let Some(name) = function.name {
                self.name.push_str(&name);
            }
            match function.arguments {
                Some(Value::String(arguments)) => self.arguments.push_str(&arguments),
                Some(Value::Object(arguments)) => {
                    self.arguments
                        .push_str(&Value::Object(arguments).to_string());
                }
                Some(_) => return Err(StreamError::Invalid),
                None => {}
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<ToolCall, StreamError> {
        if self.id.is_empty()
            || self.name.is_empty()
            || !serde_json::from_str::<Value>(&self.arguments).is_ok_and(|args| args.is_object())
        {
            return Err(StreamError::Invalid);
        }
        Ok(ToolCall {
            id: self.id,
            kind: "function".into(),
            function: FunctionCall {
                name: self.name,
                arguments: self.arguments,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delimiters_and_unicode_can_cross_any_chunk_boundary() {
        let wire = "\u{feff}: heartbeat\r\ndata: {\rdata: \"choices\":[{\"delta\":{\"content\":\"第一段\"}}]}\r\n\r\n\
                    data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                    data: {\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2}}\n\n";
        let mut decoder = Decoder::default();
        let mut text = String::new();
        let mut sink = |delta: &str| {
            text.push_str(delta);
            Ok(())
        };
        for byte in wire.as_bytes() {
            assert!(!decoder.push(std::slice::from_ref(byte), &mut sink).unwrap());
        }
        let reply = decoder.finish(&mut sink).unwrap();
        assert_eq!(text, "第一段");
        assert_eq!(reply.message.content.as_deref(), Some("第一段"));
        assert_eq!(reply.usage.total(), 6);
    }

    #[test]
    fn context_limit_event_only_allows_a_fresh_turn_before_visible_text() {
        let mut sink = |_: &str| Ok(());
        let error = b"data: {\"error\":{\"code\":\"context_length_exceeded\"}}\n\n";
        let mut decoder = Decoder::default();
        assert_eq!(
            decoder.push(error, &mut sink),
            Err(StreamError::ContextOverflow)
        );
        let mut decoder = Decoder::default();
        decoder
            .push(
                br#"data: {"choices":[{"delta":{"content":"partial"}}]}"#,
                &mut sink,
            )
            .unwrap();
        decoder.push(b"\n\n", &mut sink).unwrap();
        assert_eq!(decoder.push(error, &mut sink), Err(StreamError::Provider));
        assert!(matches!(
            decoder.finish(&mut sink),
            Err(StreamError::Interrupted)
        ));
    }

    #[test]
    fn incomplete_tool_arguments_fail_even_if_done_arrived() {
        let mut decoder = Decoder::default();
        let mut sink = |_: &str| Ok(());
        let event = br#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"one","function":{"name":"echo","arguments":"{"}}]}}]}"#;
        decoder.push(event, &mut sink).unwrap();
        assert!(decoder.push(b"\n\ndata: [DONE]\n\n", &mut sink).unwrap());
        assert!(matches!(
            decoder.finish(&mut sink),
            Err(StreamError::Invalid)
        ));
    }
}

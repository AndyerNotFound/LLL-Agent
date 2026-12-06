//! Per-provider reduction of tool call details in outgoing model requests.
//!
//! A provider document can set `return_tool_call_details: false` when the endpoint
//! must not receive local tool input or output. In that mode:
//!
//! * a successful tool result is replaced with a short acknowledgement before the
//!   request is built, so its content never leaves the process;
//! * an error result keeps its text, because a model still needs the failure to
//!   recover;
//! * tool arguments are reduced to a bounded, still-valid JSON body.
//!
//! The conversation transcript itself is never modified. Only the request built for
//! that provider, and the live take harvested for the host, use the reduction. A
//! later request to a provider with details enabled still sees the complete history,
//! and local compaction, task criteria and the optimizer keep their full copies.

use crate::model::{Message, Role, ToolCall};
use serde_json::Value;
use std::borrow::Cow;

/// Longest re-serialized argument body kept for a provider that withholds details.
///
/// The value is deliberately small: the body only tells the model what it asked for,
/// while the tool already ran with the complete arguments before this reduction.
pub(crate) const PARTIAL_ARGUMENTS_BYTES: usize = 512;

/// Longest individual string value kept inside a partial argument body.
const PARTIAL_ARGUMENT_STRING_CHARS: usize = 64;

/// Whether the provider that serves a request receives complete tool details.
///
/// The reduction is a transport policy, not a transcript edit: the same history can
/// be sent to several providers in one run, each with its own setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolDetail {
    /// Send complete arguments and complete results.
    #[default]
    Full,
    /// Withhold successful output and shorten arguments; keep error text.
    ErrorsOnly,
}

impl ToolDetail {
    pub fn keeps_successful_output(self) -> bool {
        self == Self::Full
    }
}

/// A bounded, valid-JSON view of one tool call's request body.
///
/// Arguments normally arrive as a JSON object encoded in a string. Long string
/// values are shortened in place so the structure survives replay; a document that
/// is not JSON, or still too large after shortening, collapses to a marker object.
/// The result is always parseable JSON, which every supported provider needs to
/// replay the assistant turn.
pub(crate) fn partial_arguments(arguments: &str) -> String {
    let trimmed = arguments.trim();
    if trimmed.is_empty() {
        return "{}".into();
    }
    let Ok(mut value) = serde_json::from_str::<Value>(trimmed) else {
        return marker(trimmed.len());
    };
    shorten_strings(&mut value);
    match serde_json::to_string(&value) {
        Ok(rendered) if rendered.len() <= PARTIAL_ARGUMENTS_BYTES => rendered,
        _ => marker(trimmed.len()),
    }
}

fn marker(bytes: usize) -> String {
    format!("{{\"_partial\":true,\"bytes\":{bytes}}}")
}

fn shorten_strings(value: &mut Value) {
    match value {
        Value::String(text) if text.chars().count() > PARTIAL_ARGUMENT_STRING_CHARS => {
            let mut shortened: String = text.chars().take(PARTIAL_ARGUMENT_STRING_CHARS).collect();
            shortened.push('…');
            *text = shortened;
        }
        Value::Array(items) => items.iter_mut().for_each(shorten_strings),
        Value::Object(map) => map.values_mut().for_each(shorten_strings),
        _ => {}
    }
}

/// True when a rendered tool message carries a failure.
///
/// `ToolResult::render` is the single producer of tool message content, so the
/// prefix is a stable contract rather than a guess about arbitrary tool text.
fn is_error_content(content: &str) -> bool {
    content.starts_with("ERROR:")
}

/// What the host receives as the live text of one tool take.
pub(crate) fn take_text(result_text: &str, error: bool, detail: ToolDetail) -> String {
    if detail.keeps_successful_output() || error {
        result_text.into()
    } else {
        let bytes = result_text.len();
        format!("OK: tool output withheld ({bytes} bytes)")
    }
}

/// The request body carried by one tool take.
pub(crate) fn take_arguments(call: &ToolCall, detail: ToolDetail) -> String {
    if detail.keeps_successful_output() {
        call.function.arguments.clone()
    } else {
        partial_arguments(&call.function.arguments)
    }
}

/// Apply the provider policy to the messages of one request.
///
/// Returns a borrowed slice when nothing needs to change, so the normal path does
/// not clone the transcript.
pub fn sanitize_messages(messages: &[Message], detail: ToolDetail) -> Cow<'_, [Message]> {
    if detail.keeps_successful_output() {
        return Cow::Borrowed(messages);
    }
    let needs_reduction = messages.iter().any(|message| match message.role {
        Role::Assistant => !message.tool_calls.is_empty(),
        Role::Tool => message
            .content
            .as_deref()
            .is_some_and(|content| !is_error_content(content)),
        _ => false,
    });
    if !needs_reduction {
        return Cow::Borrowed(messages);
    }
    let mut reduced = messages.to_vec();
    for message in &mut reduced {
        match message.role {
            Role::Assistant => {
                for call in &mut message.tool_calls {
                    call.function.arguments = partial_arguments(&call.function.arguments);
                }
            }
            Role::Tool => {
                let keep = message.content.as_deref().is_some_and(is_error_content);
                if !keep {
                    message.content = Some(format!(
                        "OK: tool output withheld ({} bytes)",
                        message.text().len()
                    ));
                }
            }
            _ => {}
        }
    }
    Cow::Owned(reduced)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FunctionCall;

    fn call(arguments: &str) -> ToolCall {
        ToolCall {
            id: "call-1".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: arguments.into(),
            },
        }
    }

    fn tool_message(content: &str) -> Message {
        Message::tool("call-1", "read_file", content)
    }

    #[test]
    fn a_summary_keeps_small_arguments_parseable() {
        let rendered = partial_arguments(r#"{"path":"notes.md","line":3}"#);
        let value: Value = serde_json::from_str(&rendered).expect("valid JSON");
        assert_eq!(value["path"], "notes.md");
        assert_eq!(value["line"], 3);
    }

    #[test]
    fn a_large_document_is_shortened_without_losing_its_shape() {
        let body = serde_json::json!({
            "path": "notes.md",
            "content": "x".repeat(4096),
            "nested": {"lines": ["y".repeat(300)]}
        })
        .to_string();
        let rendered = partial_arguments(&body);
        assert!(rendered.len() <= PARTIAL_ARGUMENTS_BYTES);
        let value: Value = serde_json::from_str(&rendered).expect("valid JSON");
        assert_eq!(value["path"], "notes.md");
        assert!(value["content"].as_str().unwrap().chars().count() <= 65);
        assert!(
            value["nested"]["lines"][0]
                .as_str()
                .unwrap()
                .chars()
                .count()
                <= 65
        );
    }

    #[test]
    fn an_unparseable_body_becomes_a_marker_instead_of_leaking() {
        let rendered = partial_arguments("{not json");
        let value: Value = serde_json::from_str(&rendered).expect("valid JSON");
        assert_eq!(value["_partial"], true);
        assert_eq!(value["bytes"], 9);
        assert_eq!(partial_arguments(""), "{}");
    }

    #[test]
    fn a_short_argument_body_survives_further_sanitizing() {
        let once = partial_arguments(r#"{"a":"b"}"#);
        assert_eq!(&*once, r#"{"a":"b"}"#);
        assert_eq!(&*partial_arguments(&once), r#"{"a":"b"}"#);
    }

    #[test]
    fn sanitizing_withholds_success_but_keeps_errors_and_other_roles() {
        let messages = vec![
            Message::user("look"),
            Message::assistant_calls(None, vec![call(r#"{"content":"secret"}"#)]),
            tool_message("OK: secret"),
            tool_message("ERROR: missing file"),
        ];
        let Cow::Owned(reduced) = sanitize_messages(&messages, ToolDetail::ErrorsOnly) else {
            panic!("expected an owned reduction")
        };
        assert_eq!(reduced[0].text(), "look");
        assert_eq!(
            reduced[1].tool_calls[0].function.arguments,
            r#"{"content":"secret"}"#
        );
        assert_eq!(reduced[2].text(), "OK: tool output withheld (10 bytes)");
        assert_eq!(reduced[3].text(), "ERROR: missing file");
    }

    #[test]
    fn full_detail_borrows_the_original_history() {
        let messages = vec![tool_message("OK: secret")];
        let borrowed = sanitize_messages(&messages, ToolDetail::Full);
        assert!(matches!(borrowed, Cow::Borrowed(_)));
        assert_eq!(borrowed[0].text(), "OK: secret");
    }

    #[test]
    fn take_arguments_follow_the_same_policy() {
        let small = call(r#"{"content":"x"}"#);
        assert_eq!(
            take_arguments(&small, ToolDetail::Full),
            r#"{"content":"x"}"#
        );
        assert_eq!(
            take_arguments(&small, ToolDetail::ErrorsOnly),
            r#"{"content":"x"}"#
        );
        let long = call(&format!(r#"{{"content":"{}"}}"#, "x".repeat(2048)));
        assert!(take_arguments(&long, ToolDetail::ErrorsOnly).len() <= PARTIAL_ARGUMENTS_BYTES);
    }

    #[test]
    fn take_text_keeps_failures_and_hides_success_when_asked() {
        assert_eq!(
            take_text("ERROR: nope", true, ToolDetail::ErrorsOnly),
            "ERROR: nope"
        );
        assert_eq!(
            take_text("OK: hidden", false, ToolDetail::ErrorsOnly),
            "OK: tool output withheld (10 bytes)"
        );
        assert_eq!(take_text("OK: shown", false, ToolDetail::Full), "OK: shown");
    }
}

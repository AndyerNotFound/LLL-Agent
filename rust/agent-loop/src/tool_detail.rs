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
use crate::result_selector::{parse_selector_value, select_result, SelectorInput};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};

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
///
/// A tool call that asked for a `result_selector` is answered with its selection view
/// in every mode: the model explicitly narrowed the result, and that view is already
/// bounded. Error results are never filtered.
pub fn sanitize_messages(messages: &[Message], detail: ToolDetail) -> Cow<'_, [Message]> {
    let mut selectors = selectors_for(messages);
    let needs_selector = has_selectors(&selectors);
    if detail.keeps_successful_output() && !needs_selector {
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
    if !needs_reduction && !needs_selector {
        return Cow::Borrowed(messages);
    }
    let mut reduced = messages.to_vec();
    for message in &mut reduced {
        match message.role {
            Role::Assistant => {
                if !detail.keeps_successful_output() {
                    for call in &mut message.tool_calls {
                        call.function.arguments = partial_arguments(&call.function.arguments);
                    }
                }
            }
            Role::Tool => {
                if apply_selector(message, &mut selectors) {
                    continue;
                }
                let keep = message.content.as_deref().is_some_and(is_error_content);
                if !keep && !detail.keeps_successful_output() {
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

/// Apply only the per-call result selector, leaving every other message untouched.
///
/// Compaction renders tool results into a summarization prompt, which bypasses the
/// request-level reduction; the summary must describe the selected view, not the
/// unfiltered output.
pub(crate) fn apply_result_selectors(messages: &[Message]) -> Cow<'_, [Message]> {
    let mut selectors = selectors_for(messages);
    if !has_selectors(&selectors) {
        return Cow::Borrowed(messages);
    }
    let mut projected = messages.to_vec();
    let mut changed = false;
    for message in &mut projected {
        changed |= apply_selector(message, &mut selectors);
    }
    if changed {
        Cow::Owned(projected)
    } else {
        Cow::Borrowed(messages)
    }
}

/// Each call's selector in occurrence order, keyed by call id.
///
/// Missing selectors occupy a queue slot too, so a reused id cannot borrow a later
/// call's selector. Tool replies consume one slot whether they succeeded or failed.
fn selectors_for(messages: &[Message]) -> HashMap<String, VecDeque<SelectorInput>> {
    let mut selectors: HashMap<String, VecDeque<SelectorInput>> = HashMap::new();
    for message in messages {
        for call in &message.tool_calls {
            let selector = call
                .result_selector()
                .map_or(SelectorInput::Missing, |raw| parse_selector_value(&raw));
            selectors
                .entry(call.id.clone())
                .or_default()
                .push_back(selector);
        }
    }
    selectors
}

fn has_selectors(selectors: &HashMap<String, VecDeque<SelectorInput>>) -> bool {
    selectors
        .values()
        .flatten()
        .any(|selector| !matches!(selector, SelectorInput::Missing))
}

/// Rewrite one tool message to the view its call selected.
///
/// A failure consumes its call's selector while keeping the failure text intact.
fn apply_selector(
    message: &mut Message,
    selectors: &mut HashMap<String, VecDeque<SelectorInput>>,
) -> bool {
    if message.role != Role::Tool {
        return false;
    }
    let Some(input) = message
        .tool_call_id
        .as_deref()
        .and_then(|id| selectors.get_mut(id))
        .and_then(VecDeque::pop_front)
    else {
        return false;
    };
    if matches!(input, SelectorInput::Missing)
        || message.content.as_deref().is_some_and(is_error_content)
    {
        return false;
    }
    let content = message.text();
    let (prefix, body) = match content.strip_prefix("OK: ") {
        Some(rest) => ("OK: ", rest),
        None => ("", content),
    };
    message.content = Some(format!("{prefix}{}", select_result(body, &input)));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FunctionCall;
    use serde_json::json;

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

    fn selected_call(id: &str, selector: Value) -> ToolCall {
        let mut arguments = json!({"path":"notes.md"});
        arguments["result_selector"] = selector;
        ToolCall {
            id: id.into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: arguments.to_string(),
            },
        }
    }

    #[test]
    fn a_selected_result_is_narrowed_in_both_detail_modes_and_errors_are_kept() {
        let messages = vec![
            Message::assistant_calls(
                None,
                vec![
                    selected_call(
                        "c1",
                        json!({"mode":"line_range","start_line":2,"end_line":2}),
                    ),
                    selected_call("c2", json!({"mode":"line_match","field":"x"})),
                ],
            ),
            Message::tool(
                "c1",
                "read_file",
                "OK: private first\nwanted second\nprivate third",
            ),
            Message::tool("c2", "read_file", "ERROR: missing file"),
        ];
        for detail in [ToolDetail::Full, ToolDetail::ErrorsOnly] {
            let Cow::Owned(reduced) = sanitize_messages(&messages, detail) else {
                panic!("a selected call must narrow the request view in {detail:?}");
            };
            let selected: Value =
                serde_json::from_str(reduced[1].text().strip_prefix("OK: ").expect("OK prefix"))
                    .unwrap();
            assert_eq!(selected["kind"], "result_selection");
            assert_eq!(selected["status"], "selected");
            assert_eq!(selected["mode"], "line_range");
            assert_eq!(selected["content"], "2: wanted second\n");
            assert_eq!(
                reduced[2].text(),
                "ERROR: missing file",
                "a failure that asked for a selection keeps its error text"
            );
            assert_eq!(
                reduced[0].tool_calls[1].function.arguments,
                messages[0].tool_calls[1].function.arguments,
                "the call keeps its selector on the wire for replay"
            );
        }
    }

    #[test]
    fn reused_call_ids_consume_selectors_in_occurrence_order_after_errors() {
        let first = selected_call("same", json!({"mode":"line_match","field":"first"}));
        let second = selected_call("same", json!({"mode":"line_match","field":"second"}));
        let messages = vec![
            Message::assistant_calls(None, vec![first]),
            Message::tool("same", "read_file", "ERROR: first call failed"),
            Message::assistant_calls(None, vec![second]),
            Message::tool(
                "same",
                "read_file",
                "first line\nsecond wanted\nprivate line",
            ),
        ];

        let Cow::Owned(projected) = sanitize_messages(&messages, ToolDetail::Full) else {
            panic!("the second result must be selected");
        };

        assert_eq!(projected[1].text(), "ERROR: first call failed");
        let selected: Value = serde_json::from_str(projected[3].text()).unwrap();
        assert_eq!(selected["status"], "selected");
        assert_eq!(selected["content"], "2: second wanted\n");
    }

    #[test]
    fn a_missing_selector_keeps_its_slot_before_a_reused_id_with_a_selector() {
        let messages = vec![
            Message::assistant_calls(None, vec![call(r#"{"path":"first.md"}"#)]),
            Message::tool("call-1", "read_file", "OK: first full result"),
            Message::assistant_calls(
                None,
                vec![selected_call(
                    "call-1",
                    json!({"mode":"line_range","start_line":2,"end_line":2}),
                )],
            ),
            Message::tool(
                "call-1",
                "read_file",
                "OK: private first\nwanted second\nprivate third",
            ),
        ];

        let Cow::Owned(projected) = sanitize_messages(&messages, ToolDetail::Full) else {
            panic!("the second result must be selected");
        };

        assert_eq!(projected[1].text(), "OK: first full result");
        let selected: Value =
            serde_json::from_str(projected[3].text().strip_prefix("OK: ").unwrap()).unwrap();
        assert_eq!(selected["content"], "2: wanted second\n");
    }

    #[test]
    fn a_call_without_a_selector_keeps_the_detail_policy() {
        let messages = vec![
            Message::assistant_calls(None, vec![call(r#"{"path":"notes.md"}"#)]),
            Message::tool("call-1", "read_file", "OK: private body"),
        ];
        let Cow::Borrowed(borrowed) = sanitize_messages(&messages, ToolDetail::Full) else {
            panic!("nothing to change in full mode");
        };
        assert_eq!(borrowed[1].text(), "OK: private body");
        let Cow::Owned(reduced) = sanitize_messages(&messages, ToolDetail::ErrorsOnly) else {
            panic!("errors-only must withhold the output");
        };
        assert_eq!(reduced[1].text(), "OK: tool output withheld (16 bytes)");
    }

    #[test]
    fn an_invalid_selector_or_a_missing_match_never_falls_back_to_the_output() {
        let messages = vec![
            Message::assistant_calls(
                None,
                vec![
                    selected_call("c1", json!({"mode":"line_match"})),
                    selected_call("c2", json!({"mode":"line_match","field":"absent"})),
                ],
            ),
            Message::tool("c1", "read_file", "OK: private body"),
            Message::tool("c2", "read_file", "OK: private body"),
        ];
        let Cow::Owned(reduced) = sanitize_messages(&messages, ToolDetail::Full) else {
            panic!("selectors are present");
        };
        let invalid: Value =
            serde_json::from_str(reduced[1].text().strip_prefix("OK: ").unwrap()).unwrap();
        assert_eq!(invalid["status"], "invalid_selector");
        assert_eq!(invalid["error"], "choose_exactly_one_of_field_or_regex");
        let missing: Value =
            serde_json::from_str(reduced[2].text().strip_prefix("OK: ").unwrap()).unwrap();
        assert_eq!(missing["status"], "no_match");
        assert!(missing.get("content").is_none());
        assert!(!reduced[1].text().contains("private body"));
        assert!(!reduced[2].text().contains("private body"));
    }

    #[test]
    fn result_selectors_are_projected_without_the_detail_reduction() {
        let messages = vec![
            Message::assistant_calls(
                None,
                vec![selected_call(
                    "c1",
                    json!({"mode":"json_pointer","pointer":"/text"}),
                )],
            ),
            Message::tool(
                "c1",
                "read_file",
                "OK: {\"path\":\"notes.md\",\"text\":\"kept line\"}",
            ),
        ];
        let Cow::Owned(projected) = apply_result_selectors(&messages) else {
            panic!("a selector is present");
        };
        let selected: Value =
            serde_json::from_str(projected[1].text().strip_prefix("OK: ").unwrap()).unwrap();
        assert_eq!(selected["content"], "kept line");
        assert_eq!(
            projected[0].tool_calls[0].function.arguments,
            messages[0].tool_calls[0].function.arguments
        );
        assert!(matches!(
            apply_result_selectors(&[Message::tool("c1", "read_file", "OK: plain")]),
            Cow::Borrowed(_)
        ));
    }
}

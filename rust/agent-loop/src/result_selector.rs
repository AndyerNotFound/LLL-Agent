//! Generic, bounded post-processing for one tool result.
//!
//! The registry adds this selector to every object tool schema and the loop removes it
//! before calling tool code. The provider request applies it to the result already stored
//! in local history, so tool implementations need no selector-specific wrapper.

use regex::RegexBuilder;
use serde_json::{json, Map, Value};

pub(crate) const RESULT_SELECTOR_KEY: &str = "result_selector";
const MAX_SELECTOR_BYTES: usize = 2 * 1024;
const MAX_POINTER_BYTES: usize = 1024;
const MAX_FIELD_BYTES: usize = 1024;
const MAX_REGEX_BYTES: usize = 256;
const MAX_OUTPUT_BYTES: usize = 8 * 1024;
const MAX_MATCH_LINES: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SelectorInput {
    Missing,
    Valid(Selector),
    Invalid(&'static str),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Selector {
    JsonPointer {
        pointer: String,
        part_index: Option<usize>,
    },
    LineRange {
        start_line: usize,
        end_line: usize,
        part_index: Option<usize>,
    },
    LineMatch {
        field: Option<String>,
        regex: Option<String>,
        ignore_case: bool,
        part_index: Option<usize>,
    },
}

impl Selector {
    fn mode(&self) -> &'static str {
        match self {
            Self::JsonPointer { .. } => "json_pointer",
            Self::LineRange { .. } => "line_range",
            Self::LineMatch { .. } => "line_match",
        }
    }

    fn part_index(&self) -> Option<usize> {
        match self {
            Self::JsonPointer { part_index, .. }
            | Self::LineRange { part_index, .. }
            | Self::LineMatch { part_index, .. } => *part_index,
        }
    }
}

pub(crate) fn selector_schema() -> Value {
    json!({
        "type": "object",
        "description": "Select a bounded view of this tool's result. The tool still runs once. Background dispatch results contain only a task handle; select output on a later read or inspect call.",
        "properties": {
            "mode": {
                "type": "string",
                "enum": ["json_pointer", "line_range", "line_match"],
                "description": "Selection mode: json_pointer, line_range, or line_match."
            },
            "pointer": {
                "type": "string",
                "description": "RFC 6901 JSON Pointer. Required for json_pointer."
            },
            "start_line": {
                "type": "integer",
                "minimum": 1,
                "description": "1-based inclusive first line. Required for line_range."
            },
            "end_line": {
                "type": "integer",
                "minimum": 1,
                "description": "1-based inclusive last line. Required for line_range."
            },
            "field": {
                "type": "string",
                "minLength": 1,
                "description": "Exact substring for line_match. Choose this or regex."
            },
            "regex": {
                "type": "string",
                "minLength": 1,
                "description": "Linear-time regular expression for line_match, at most 256 UTF-8 bytes. Choose this or field."
            },
            "ignore_case": {
                "type": "boolean",
                "default": false,
                "description": "Match field or regex without case sensitivity."
            },
            "part_index": {
                "type": "integer",
                "minimum": 0,
                "description": "Zero-based Text part to select. Required when a result has multiple content parts."
            }
        },
        "required": ["mode"],
        "additionalProperties": false
    })
}

/// Add the common selector property to every object tool schema.
pub(crate) fn schema_with_result_selector(parameters: &Value) -> Value {
    let mut schema = match parameters.as_object() {
        Some(object) => object.clone(),
        None => Map::new(),
    };
    if !schema.get("type").is_some_and(|kind| kind == "object") {
        schema.insert("type".into(), Value::String("object".into()));
    }
    let mut properties = schema
        .remove("properties")
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    properties.insert(RESULT_SELECTOR_KEY.into(), selector_schema());
    schema.insert("properties".into(), Value::Object(properties));
    if let Some(required) = schema.get_mut("required").and_then(Value::as_array_mut) {
        required.retain(|field| field.as_str() != Some(RESULT_SELECTOR_KEY));
    }
    Value::Object(schema)
}

/// Remove only the wrapper field before a native tool validates or executes its arguments.
pub(crate) fn without_result_selector(arguments: &Value) -> Value {
    let Some(object) = arguments.as_object() else {
        return arguments.clone();
    };
    if !object.contains_key(RESULT_SELECTOR_KEY) {
        return arguments.clone();
    }
    let mut clean = object.clone();
    clean.remove(RESULT_SELECTOR_KEY);
    Value::Object(clean)
}

/// The selector a call attached to its arguments, if the model sent one.
///
/// Production code reads [`ToolCall::result_selector`](crate::model::ToolCall::result_selector)
/// instead; this entry point exists for tests that start from raw arguments.
#[cfg(test)]
pub(crate) fn parse_selector(arguments: &Value) -> SelectorInput {
    match arguments
        .as_object()
        .and_then(|object| object.get(RESULT_SELECTOR_KEY))
    {
        Some(raw) => parse_selector_value(raw),
        None => SelectorInput::Missing,
    }
}

/// Validate one `result_selector` value on its own.
pub(crate) fn parse_selector_value(raw: &Value) -> SelectorInput {
    if raw.to_string().len() > MAX_SELECTOR_BYTES {
        return SelectorInput::Invalid("selector_too_large");
    }
    let Some(object) = raw.as_object() else {
        return SelectorInput::Invalid("selector_must_be_an_object");
    };
    let Some(mode) = object.get("mode").and_then(Value::as_str) else {
        return SelectorInput::Invalid("mode_required");
    };
    let part_index = match object.get("part_index") {
        None => None,
        Some(Value::Number(number)) => match number
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
        {
            Some(value) => Some(value),
            None => return SelectorInput::Invalid("part_index_must_be_nonnegative"),
        },
        Some(_) => return SelectorInput::Invalid("part_index_must_be_nonnegative"),
    };
    let ignore_case = match object.get("ignore_case") {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return SelectorInput::Invalid("ignore_case_must_be_boolean"),
    };

    let allowed = match mode {
        "json_pointer" => &["mode", "pointer", "part_index"][..],
        "line_range" => &["mode", "start_line", "end_line", "part_index"][..],
        "line_match" => &["mode", "field", "regex", "ignore_case", "part_index"][..],
        _ => return SelectorInput::Invalid("unsupported_mode"),
    };
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return SelectorInput::Invalid("unknown_selector_field");
    }

    let selector = match mode {
        "json_pointer" => {
            let Some(pointer) = object.get("pointer").and_then(Value::as_str) else {
                return SelectorInput::Invalid("pointer_required");
            };
            if pointer.len() > MAX_POINTER_BYTES {
                return SelectorInput::Invalid("pointer_too_large");
            }
            Selector::JsonPointer {
                pointer: pointer.into(),
                part_index,
            }
        }
        "line_range" => {
            let Some(start_line) = object
                .get("start_line")
                .and_then(Value::as_u64)
                .and_then(|value| usize::try_from(value).ok())
                .filter(|value| *value > 0)
            else {
                return SelectorInput::Invalid("start_line_must_be_positive");
            };
            let Some(end_line) = object
                .get("end_line")
                .and_then(Value::as_u64)
                .and_then(|value| usize::try_from(value).ok())
                .filter(|value| *value >= start_line)
            else {
                return SelectorInput::Invalid("end_line_must_be_at_least_start_line");
            };
            Selector::LineRange {
                start_line,
                end_line,
                part_index,
            }
        }
        "line_match" => {
            let field = object.get("field").and_then(Value::as_str);
            let regex = object.get("regex").and_then(Value::as_str);
            if field.is_some() == regex.is_some() {
                return SelectorInput::Invalid("choose_exactly_one_of_field_or_regex");
            }
            if let Some(field) = field {
                if field.is_empty() || field.len() > MAX_FIELD_BYTES {
                    return SelectorInput::Invalid("field_must_be_nonempty_and_bounded");
                }
            }
            if let Some(regex) = regex {
                if regex.is_empty() || regex.len() > MAX_REGEX_BYTES {
                    return SelectorInput::Invalid("regex_must_be_nonempty_and_at_most_256_bytes");
                }
            }
            Selector::LineMatch {
                field: field.map(str::to_owned),
                regex: regex.map(str::to_owned),
                ignore_case,
                part_index,
            }
        }
        _ => unreachable!("mode validated above"),
    };
    SelectorInput::Valid(selector)
}

/// Return a structured status object for a requested selection.
pub(crate) fn select_result(content: &str, request: &SelectorInput) -> Value {
    match request {
        SelectorInput::Missing => {
            json!({"kind":"result_selection","status":"missing_selector"})
        }
        SelectorInput::Invalid(reason) => json!({
            "kind":"result_selection",
            "status":"invalid_selector",
            "error":reason
        }),
        SelectorInput::Valid(selector) => select_with_selector(content, selector),
    }
}

fn select_with_selector(content: &str, selector: &Selector) -> Value {
    let part_index = selector.part_index().unwrap_or(0);
    let text = match select_text_part(content, selector.part_index()) {
        Ok(text) => text,
        Err(reason) => return status(selector, "invalid_selector", Some(reason), part_index),
    };
    match selector {
        Selector::JsonPointer { pointer, .. } => {
            let tokens = match pointer_tokens(pointer) {
                Ok(tokens) => tokens,
                Err(()) => {
                    return status(
                        selector,
                        "invalid_selector",
                        Some("invalid_json_pointer"),
                        part_index,
                    )
                }
            };
            let value: Value = match serde_json::from_str(&text) {
                Ok(value) => value,
                Err(_) => {
                    return status(
                        selector,
                        "invalid_selector",
                        Some("selected_part_is_not_json"),
                        part_index,
                    )
                }
            };
            let Some(selected_value) = walk_pointer(&value, &tokens) else {
                return status(selector, "no_match", None, part_index);
            };
            // Measure before serializing: a large selected node must not become one string just
            // to discover that it does not fit the budget.
            let envelope = selected_json(selector, part_index, &Value::Null, false)
                .to_string()
                .len();
            let budget = MAX_OUTPUT_BYTES.saturating_sub(envelope.saturating_sub("null".len()));
            if json_size(selected_value, budget).is_none() {
                return status(
                    selector,
                    "selector_output_too_large",
                    Some("narrow_the_selector"),
                    part_index,
                );
            }
            selected_json(selector, part_index, selected_value, false)
        }
        Selector::LineRange {
            start_line,
            end_line,
            ..
        } => {
            // Bound the intermediate buffer: a range that spans a huge file must not collect
            // every line before `render_lines` trims the list to MAX_MATCH_LINES.
            let first = *start_line;
            let last = *end_line;
            let selected = text
                .lines()
                .enumerate()
                .skip(first - 1)
                .take(last - first + 1)
                .take(MAX_MATCH_LINES + 1)
                .map(|(index, line)| (index + 1, line))
                .collect::<Vec<_>>();
            render_lines(selector, part_index, selected)
        }
        Selector::LineMatch {
            field,
            regex,
            ignore_case,
            ..
        } => {
            let compiled = match regex.as_deref() {
                Some(pattern) => match RegexBuilder::new(pattern)
                    .case_insensitive(*ignore_case)
                    .build()
                {
                    Ok(regex) => Some(regex),
                    Err(_) => {
                        return status(
                            selector,
                            "invalid_selector",
                            Some("invalid_regex"),
                            part_index,
                        )
                    }
                },
                None => None,
            };
            let needle = field.as_deref().map(|value| {
                if *ignore_case {
                    value.to_lowercase()
                } else {
                    value.to_owned()
                }
            });
            let selected = text
                .lines()
                .enumerate()
                .filter_map(|(index, line)| {
                    let matched = if let Some(regex) = &compiled {
                        regex.is_match(line)
                    } else if let Some(needle) = &needle {
                        if *ignore_case {
                            line.to_lowercase().contains(needle)
                        } else {
                            line.contains(needle)
                        }
                    } else {
                        false
                    };
                    matched.then_some((index + 1, line))
                })
                .take(MAX_MATCH_LINES + 1)
                .collect::<Vec<_>>();
            render_lines(selector, part_index, selected)
        }
    }
}

fn select_text_part(content: &str, part_index: Option<usize>) -> Result<String, &'static str> {
    let value = serde_json::from_str::<Value>(content.trim()).ok();
    let parts = value
        .as_ref()
        .and_then(Value::as_object)
        .and_then(|object| object.get("content"))
        .and_then(Value::as_array)
        .filter(|parts| {
            parts.iter().any(|part| {
                part.get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|kind| {
                        matches!(
                            kind,
                            "text" | "image" | "audio" | "resource" | "resource_link"
                        )
                    })
            })
        });
    if let Some(parts) = parts {
        let Some(index) = part_index else {
            if parts.len() != 1 {
                return Err("part_index_required");
            }
            return text_content_part(&parts[0]);
        };
        let Some(part) = parts.get(index) else {
            return Err("part_index_out_of_range");
        };
        return text_content_part(part);
    }
    match part_index {
        None | Some(0) => Ok(content.to_owned()),
        Some(_) => Err("part_index_out_of_range"),
    }
}

fn text_content_part(part: &Value) -> Result<String, &'static str> {
    if part.get("type").and_then(Value::as_str) != Some("text") {
        return Err("selected_part_is_not_text");
    }
    part.get("text")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or("selected_part_is_not_text")
}

fn pointer_tokens(pointer: &str) -> Result<Vec<String>, ()> {
    if pointer.is_empty() {
        return Ok(Vec::new());
    }
    if !pointer.starts_with('/') {
        return Err(());
    }
    pointer[1..]
        .split('/')
        .map(|token| {
            let mut decoded = String::with_capacity(token.len());
            let mut chars = token.chars();
            while let Some(character) = chars.next() {
                if character != '~' {
                    decoded.push(character);
                    continue;
                }
                match chars.next() {
                    Some('0') => decoded.push('~'),
                    Some('1') => decoded.push('/'),
                    _ => return Err(()),
                }
            }
            Ok(decoded)
        })
        .collect()
}

fn walk_pointer<'a>(root: &'a Value, tokens: &[String]) -> Option<&'a Value> {
    tokens
        .iter()
        .try_fold(root, |current, token| match current {
            Value::Object(object) => object.get(token),
            Value::Array(array) => {
                if token.len() > 1 && token.starts_with('0') {
                    return None;
                }
                token
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| array.get(index))
            }
            _ => None,
        })
}

/// One selected view. Both the text and the JSON-pointer paths build it here so the envelope
/// is measured and produced by the same code.
fn selected_json(
    selector: &Selector,
    part_index: usize,
    content: &Value,
    truncated: bool,
) -> Value {
    json!({
        "kind":"result_selection",
        "status":"selected",
        "mode":selector.mode(),
        "part_index":part_index,
        "content":content,
        "truncated":truncated
    })
}

/// Count the bytes `serde_json` would write for `value`, giving up as soon as `limit` is passed
/// so an oversized selected node is never serialized just to be rejected.
fn json_size(value: &Value, limit: usize) -> Option<usize> {
    fn add(size: &mut usize, amount: usize, limit: usize) -> Option<()> {
        *size = size.checked_add(amount)?;
        (*size <= limit).then_some(())
    }

    fn add_string(size: &mut usize, text: &str, limit: usize) -> Option<()> {
        add(size, 2, limit)?;
        for character in text.chars() {
            let bytes = match character {
                '"' | '\\' => 2,
                '\u{08}' | '\u{09}' | '\u{0a}' | '\u{0c}' | '\u{0d}' => 2,
                character if (character as u32) < 0x20 => 6,
                character => character.len_utf8(),
            };
            add(size, bytes, limit)?;
        }
        Some(())
    }

    fn add_value(size: &mut usize, value: &Value, limit: usize) -> Option<()> {
        match value {
            Value::Null => add(size, 4, limit),
            Value::Bool(true) => add(size, 4, limit),
            Value::Bool(false) => add(size, 5, limit),
            Value::Number(number) => add(size, number.to_string().len(), limit),
            Value::String(text) => add_string(size, text, limit),
            Value::Array(items) => {
                add(size, 1, limit)?;
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        add(size, 1, limit)?;
                    }
                    add_value(size, item, limit)?;
                }
                add(size, 1, limit)
            }
            Value::Object(object) => {
                add(size, 1, limit)?;
                for (index, (key, item)) in object.iter().enumerate() {
                    if index > 0 {
                        add(size, 1, limit)?;
                    }
                    add_string(size, key, limit)?;
                    add(size, 1, limit)?;
                    add_value(size, item, limit)?;
                }
                add(size, 1, limit)
            }
        }
    }

    let mut size = 0;
    add_value(&mut size, value, limit).map(|()| size)
}

fn render_lines(selector: &Selector, part_index: usize, lines: Vec<(usize, &str)>) -> Value {
    if lines.is_empty() {
        return status(selector, "no_match", None, part_index);
    }
    let mut content = String::new();
    let mut truncated = lines.len() > MAX_MATCH_LINES;
    for (line_number, line) in lines.into_iter().take(MAX_MATCH_LINES) {
        // Avoid copying a single oversized line. Text selectors keep complete lines only.
        if line.len() > MAX_OUTPUT_BYTES {
            truncated = true;
            break;
        }
        let rendered = format!("{line_number}: {line}\n");
        let candidate = format!("{content}{rendered}");
        // Include JSON escaping and the result envelope in the advertised 8 KiB budget.
        // Measure with `truncated: false`: it is the longer spelling, so a line that fits
        // here also fits when the flag later flips to true.
        if selected_lines(selector, part_index, candidate.clone(), false)
            .to_string()
            .len()
            > MAX_OUTPUT_BYTES
        {
            truncated = true;
            break;
        }
        content = candidate;
    }
    let result = selected_lines(selector, part_index, content, truncated);
    if result.to_string().len() > MAX_OUTPUT_BYTES {
        status(
            selector,
            "selector_output_too_large",
            Some("narrow_the_selector"),
            part_index,
        )
    } else {
        result
    }
}

fn selected_lines(
    selector: &Selector,
    part_index: usize,
    content: String,
    truncated: bool,
) -> Value {
    selected_json(selector, part_index, &Value::String(content), truncated)
}

fn status(selector: &Selector, status: &str, error: Option<&str>, part_index: usize) -> Value {
    let mut result = json!({
        "kind":"result_selection",
        "status":status,
        "mode":selector.mode(),
        "part_index":part_index
    });
    if let Some(error) = error {
        result["error"] = Value::String(error.to_owned());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selector(value: Value) -> SelectorInput {
        parse_selector(&json!({"result_selector":value}))
    }

    #[test]
    fn schemas_add_an_optional_selector_without_changing_required_fields() {
        let schema = schema_with_result_selector(&json!({
            "type":"object",
            "properties":{"path":{"type":"string"}},
            "required":["path"],
            "additionalProperties":false
        }));
        assert_eq!(schema["properties"]["result_selector"]["type"], "object");
        assert_eq!(schema["required"], json!(["path"]));
        assert_eq!(schema["additionalProperties"], false);
    }

    #[test]
    fn selector_is_removed_from_the_tool_arguments_but_not_other_fields() {
        let arguments = json!({
            "path":"/tmp/result.json",
            "result_selector":{"mode":"json_pointer","pointer":"/answer"}
        });
        assert_eq!(
            without_result_selector(&arguments),
            json!({"path":"/tmp/result.json"})
        );
    }

    #[test]
    fn json_pointer_selects_json_values_and_validates_pointer_escapes() {
        let selected = select_result(
            r#"{"user":{"name":"Ari","items":[4,5]}}"#,
            &selector(json!({"mode":"json_pointer","pointer":"/user/items/1"})),
        );
        assert_eq!(selected["status"], "selected");
        assert_eq!(selected["content"], 5);

        let invalid = select_result(
            r#"{"value":1}"#,
            &selector(json!({"mode":"json_pointer","pointer":"/bad~2escape"})),
        );
        assert_eq!(invalid["status"], "invalid_selector");
        assert_eq!(invalid["error"], "invalid_json_pointer");
    }

    #[test]
    fn line_selection_preserves_source_line_numbers_and_stays_bounded() {
        let selected = select_result(
            "one\ntwo\nthree\nfour",
            &selector(json!({"mode":"line_range","start_line":2,"end_line":3})),
        );
        assert_eq!(selected["content"], "2: two\n3: three\n");
        assert_eq!(selected["truncated"], false);
    }

    #[test]
    fn regex_selection_is_validated_and_caps_matching_lines() {
        let selected = select_result(
            "alpha\nBETA\ngamma",
            &selector(json!({"mode":"line_match","regex":"^b","ignore_case":true})),
        );
        assert_eq!(selected["content"], "2: BETA\n");
        assert_eq!(
            parse_selector(&json!({"result_selector":{"mode":"line_match","regex":"["}})),
            SelectorInput::Valid(Selector::LineMatch {
                field: None,
                regex: Some("[".into()),
                ignore_case: false,
                part_index: None,
            })
        );
        let invalid_regex =
            select_result("alpha", &selector(json!({"mode":"line_match","regex":"["})));
        assert_eq!(invalid_regex["error"], "invalid_regex");
    }

    #[test]
    fn multi_part_results_require_a_text_part_index() {
        let content = json!({"content":[
            {"type":"image","data":"private"},
            {"type":"text","text":"wanted"}
        ]})
        .to_string();
        let missing = select_result(
            &content,
            &selector(json!({"mode":"line_range","start_line":1,"end_line":1})),
        );
        assert_eq!(missing["error"], "part_index_required");
        let selected = select_result(
            &content,
            &selector(json!({"mode":"line_range","start_line":1,"end_line":1,"part_index":1})),
        );
        assert_eq!(selected["content"], "1: wanted\n");
    }

    #[test]
    fn a_missing_match_never_returns_the_unfiltered_result() {
        let selected = select_result(
            "private body",
            &selector(json!({"mode":"line_match","field":"absent"})),
        );
        assert_eq!(selected["status"], "no_match");
        assert!(selected.get("content").is_none());
    }

    #[test]
    fn line_matches_are_capped_at_whole_lines_within_the_byte_budget() {
        let body = (1..=150)
            .map(|n| format!("hit {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let selected = select_result(&body, &selector(json!({"mode":"line_match","field":"hit"})));
        assert_eq!(selected["status"], "selected");
        assert_eq!(selected["truncated"], true);
        let content = selected["content"].as_str().unwrap();
        assert_eq!(content.lines().count(), 100);
        assert!(content.ends_with("100: hit 100\n"));

        // One very long line exceeds the output budget on its own; nothing partial leaks.
        let long = format!("short\n{}", "x".repeat(MAX_OUTPUT_BYTES));
        let oversized = select_result(&long, &selector(json!({"mode":"line_match","regex":"."})));
        assert_eq!(oversized["truncated"], true);
        let content = oversized["content"].as_str().unwrap();
        assert!(content.contains("1: short\n"));
        assert!(!content.contains("xxxxx"));
    }

    #[test]
    fn oversized_json_nodes_and_selectors_are_reported_without_their_content() {
        let body = json!({"text":"x".repeat(MAX_OUTPUT_BYTES + 1)}).to_string();
        let selected = select_result(
            &body,
            &selector(json!({"mode":"json_pointer","pointer":"/text"})),
        );
        assert_eq!(selected["status"], "selector_output_too_large");
        assert!(selected.get("content").is_none());

        let huge = json!({"mode":"line_match","field":"y".repeat(MAX_SELECTOR_BYTES + 1)});
        assert_eq!(selector(huge), SelectorInput::Invalid("selector_too_large"));
    }

    #[test]
    fn invalid_selectors_name_the_problem_without_echoing_the_request() {
        assert_eq!(
            selector(json!("lines")),
            SelectorInput::Invalid("selector_must_be_an_object")
        );
        assert_eq!(selector(json!({})), SelectorInput::Invalid("mode_required"));
        assert_eq!(
            selector(json!({"mode":"pages"})),
            SelectorInput::Invalid("unsupported_mode")
        );
        assert_eq!(
            selector(json!({"mode":"json_pointer"})),
            SelectorInput::Invalid("pointer_required")
        );
        assert_eq!(
            selector(json!({"mode":"json_pointer","pointer":"notes","field":"secret"})),
            SelectorInput::Invalid("unknown_selector_field")
        );
        // A syntactically invalid pointer passes the schema check and fails at selection.
        assert_eq!(
            select_result(
                r#"{"secret":1}"#,
                &selector(json!({"mode":"json_pointer","pointer":"secret"}))
            )["error"],
            "invalid_json_pointer"
        );
        assert_eq!(
            selector(json!({"mode":"line_range","start_line":0,"end_line":1})),
            SelectorInput::Invalid("start_line_must_be_positive")
        );
        assert_eq!(
            selector(json!({"mode":"line_range","start_line":3,"end_line":1})),
            SelectorInput::Invalid("end_line_must_be_at_least_start_line")
        );
        assert_eq!(
            selector(json!({"mode":"line_match","field":"a","regex":"b"})),
            SelectorInput::Invalid("choose_exactly_one_of_field_or_regex")
        );
        assert_eq!(
            selector(json!({"mode":"line_match","regex":"x".repeat(257)})),
            SelectorInput::Invalid("regex_must_be_nonempty_and_at_most_256_bytes")
        );
        assert_eq!(
            selector(json!({"mode":"line_match","field":"a","part_index":-1})),
            SelectorInput::Invalid("part_index_must_be_nonnegative")
        );
        assert_eq!(
            selector(json!({"mode":"line_match","field":"a","ignore_case":"yes"})),
            SelectorInput::Invalid("ignore_case_must_be_boolean")
        );
    }

    #[test]
    fn line_range_stops_at_the_same_ceiling_without_collecting_the_whole_range() {
        let body = (1..=150)
            .map(|number| number.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let selected = select_result(
            &body,
            &selector(json!({"mode":"line_range","start_line":1,"end_line":150})),
        );
        assert_eq!(selected["status"], "selected");
        assert_eq!(selected["truncated"], true);
        let content = selected["content"].as_str().unwrap();
        assert_eq!(content.lines().count(), MAX_MATCH_LINES);
        assert!(content.ends_with("100: 100\n"));
    }

    #[test]
    fn json_pointer_budget_covers_the_whole_selection_envelope() {
        let fits = select_result(
            &json!({"text":"x".repeat(MAX_OUTPUT_BYTES - 192)}).to_string(),
            &selector(json!({"mode":"json_pointer","pointer":"/text"})),
        );
        assert_eq!(fits["status"], "selected");
        assert_eq!(fits["truncated"], false);
        assert!(fits.to_string().len() <= MAX_OUTPUT_BYTES);

        // The content alone is still under 8 KiB; the envelope is what pushes it over.
        let overflows = select_result(
            &json!({"text":"x".repeat(MAX_OUTPUT_BYTES - 52)}).to_string(),
            &selector(json!({"mode":"json_pointer","pointer":"/text"})),
        );
        assert_eq!(overflows["status"], "selector_output_too_large");
        assert!(overflows.get("content").is_none());
    }
}

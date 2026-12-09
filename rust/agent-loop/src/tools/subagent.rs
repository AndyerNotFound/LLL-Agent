//! Model-facing dispatch tool for stateful sub-agents.
//!
//! Identity, admission, execution and delivery belong to the supervisor in
//! [`crate::subagent`]. This module only validates the model's arguments, hands a
//! [`DispatchRequest`] to `AgentRuntime::dispatch_subagent`, and renders the snapshot it
//! gets back. The tool never runs a child loop itself, so a dispatch can never nest a
//! task inside a task.
//!
//! Two different UIDs travel through one snapshot:
//!
//! * `uid` — the *stable* agent identity. It survives cancellation, follow-up messages
//!   and reroll lineage, and it is what `control_sub_agent` accepts.
//! * `task_uid` — the internal execution handle of the current round. It can change when
//!   the same agent is resumed, so the model should not remember it.
//!
//! A background dispatch returns the stable uid immediately and the answer arrives later
//! as one ordinary inbox message: no polling loop is needed. A foreground dispatch waits
//! for the same completion inside this step (the supervisor also unblocks on a pending
//! approval addressed to the caller), so the tool call can never deadlock waiting on a
//! decision the parent itself must make.

use crate::model::ToolCall;
use crate::outbox::OutboxPolicy;
use crate::subagent::DispatchRequest;
use crate::task::TaskKind;
use crate::tool::{Tool, ToolContext, ToolExecutionMode, ToolResult, ToolSchema};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};

pub(super) const DISPATCH_TOOL: &str = "dispatch_sub_agent";

/// Wire type of one accepted argument.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ArgKind {
    Text,
    Flag,
    TextList,
    Number,
}

/// One accepted argument of a request tool.
///
/// `values` is empty for free-form text and non-empty for enum-like fields, so the same
/// pass rejects an unknown action without inventing a second validation layer.
pub(super) struct ArgField {
    pub(super) name: &'static str,
    pub(super) kind: ArgKind,
    pub(super) required: bool,
    pub(super) values: &'static [&'static str],
}

pub(super) const fn text(name: &'static str, required: bool) -> ArgField {
    ArgField {
        name,
        kind: ArgKind::Text,
        required,
        values: &[],
    }
}

pub(super) const fn choice(
    name: &'static str,
    required: bool,
    values: &'static [&'static str],
) -> ArgField {
    ArgField {
        name,
        kind: ArgKind::Text,
        required,
        values,
    }
}

pub(super) const fn flag(name: &'static str) -> ArgField {
    ArgField {
        name,
        kind: ArgKind::Flag,
        required: false,
        values: &[],
    }
}

pub(super) const fn text_list(name: &'static str) -> ArgField {
    ArgField {
        name,
        kind: ArgKind::TextList,
        required: false,
        values: &[],
    }
}

/// Non-negative integer argument, used for bounded waits.
pub(super) const fn number(name: &'static str) -> ArgField {
    ArgField {
        name,
        kind: ArgKind::Number,
        required: false,
        values: &[],
    }
}

const DISPATCH_FIELDS: &[ArgField] = &[
    text("task", true),
    text("name", false),
    flag("background"),
    text("model", false),
    text("approver", false),
    text_list("allowed_tools"),
];

/// Validate arguments against the declared field list, then deserialize strictly.
///
/// The structural pass owns the messages the model sees: they name the offending field
/// and the accepted values, never the value that was sent, so a rejected call cannot
/// echo secrets or identifiers back into the transcript. `serde_json` stays the authority
/// for the exact wire shape; its own message is collapsed to a redacted form because it
/// quotes offending values.
pub(super) fn strict_request<T: DeserializeOwned>(
    call: &ToolCall,
    tool: &str,
    fields: &[ArgField],
) -> Result<T, String> {
    let arguments = call.parsed_arguments()?;
    let Value::Object(entries) = &arguments else {
        return Err(format!("{tool}: arguments must be a JSON object"));
    };
    if let Some(unknown) = entries
        .keys()
        .find(|key| !fields.iter().any(|field| field.name == key.as_str()))
    {
        let expected = fields
            .iter()
            .map(|field| field.name)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "{tool}: unknown field `{unknown}`; expected one of: {expected}"
        ));
    }
    for field in fields {
        match entries.get(field.name) {
            None if field.required => {
                return Err(format!("{tool}: missing required field `{}`", field.name));
            }
            None => {}
            Some(Value::Null) if field.required => {
                return Err(format!("{tool}: field `{}` must not be null", field.name));
            }
            Some(value) => {
                if let Some(problem) = field_problem(value, field) {
                    return Err(format!("{tool}: field `{}` {problem}", field.name));
                }
            }
        }
    }
    // Deserializing the original object preserves serde's duplicate-field
    // checks. Going through Value here would silently accept the last copy.
    // A call that carried the framework's result selector is the one exception:
    // the selector was removed from the parsed Value, so the raw string would
    // still contain it and fail the strict field check.
    let raw = match call.function.arguments.trim() {
        "" => "{}",
        raw => raw,
    };
    if call.result_selector().is_some() {
        serde_json::from_value(arguments)
    } else {
        serde_json::from_str(raw)
    }
    .map_err(|_| format!("{tool}: arguments do not match the tool schema"))
}

fn field_problem(value: &Value, field: &ArgField) -> Option<String> {
    match field.kind {
        ArgKind::Text => match value {
            Value::String(text) => {
                if field.values.is_empty() || field.values.contains(&text.as_str()) {
                    None
                } else {
                    Some(format!("must be one of: {}", field.values.join(", ")))
                }
            }
            Value::Null if !field.required => None,
            _ => Some("must be a string".to_string()),
        },
        ArgKind::Flag => match value {
            Value::Bool(_) | Value::Null => None,
            _ => Some("must be a boolean".to_string()),
        },
        ArgKind::TextList => match value {
            Value::Null => None,
            Value::Array(items) if items.iter().all(Value::is_string) => None,
            _ => Some("must be an array of strings".to_string()),
        },
        ArgKind::Number => match value {
            Value::Null => None,
            Value::Number(number) if number.as_u64().is_some() => None,
            _ => Some("must be a non-negative integer".to_string()),
        },
    }
}

/// Render one protocol object as the tool content.
pub(super) fn to_content_json<T: Serialize>(tool: &str, value: &T) -> Result<String, String> {
    serde_json::to_string(value)
        .map_err(|error| format!("{tool}: could not serialize the protocol payload: {error}"))
}

/// Delegation tool.
///
/// `background` defaults to `true` on `DispatchRequest`; the tool reports the stable agent
/// uid either way so a later step can query or control the same agent.
pub struct DispatchSubAgentTool;

impl Tool for DispatchSubAgentTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: DISPATCH_TOOL.into(),
            description: "Start a sub-agent that works on one task. Returns the sub-agent's stable uid. \
                 With background=true (default) the final answer arrives later as one ordinary inbox \
                 message, so do not poll in a loop: inspect reads the current state, and \
                 control_sub_agent cancels, messages, answers approvals or rerolls. With \
                 background=false this step waits for the answer and returns the finished snapshot. \
                 The response also carries task_uid, the internal handle of the current round; only \
                 uid stays the same across rounds."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "description": "What the sub-agent should do. The sub-agent sees only this text."
                    },
                    "name": {
                        "type": "string",
                        "description": "Short label for this sub-agent."
                    },
                    "background": {
                        "type": "boolean",
                        "default": true,
                        "description": "true (default) returns the stable uid immediately and delivers the answer as one inbox message; false waits in this step and returns the finished snapshot."
                    },
                    "model": {
                        "type": "string",
                        "description": "Optional model override for this sub-agent."
                    },
                    "approver": {
                        "type": "string",
                        "description": "Who answers this sub-agent's tool approvals: parent (default), user, or an ancestor agent uid."
                    },
                    "allowed_tools": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Optional tool allowlist. It narrows the inherited tool set; it never adds tools."
                    }
                },
                "required": ["task"],
                "additionalProperties": false
            }),
        }
    }

    /// Always inline: the supervisor owns admission and the background/foreground wait.
    /// Routing this tool through the task loop would nest one background task inside
    /// another and hand the model a task uid it must not query as a sub-agent.
    fn execution_mode(&self, _call: &ToolCall) -> Result<ToolExecutionMode, String> {
        Ok(ToolExecutionMode::Foreground)
    }

    /// A foreground dispatch waits for the child when `background=false`. Holding a tool
    /// permit through that wait would deadlock at `max_tool_parallelism = 1`; the child's
    /// own run is what the sub-agent lane accounts for, not this dispatch call.
    fn outbox_policy(&self) -> OutboxPolicy {
        OutboxPolicy::Bypass
    }

    fn task_kind(&self) -> TaskKind {
        TaskKind::SubAgent
    }

    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let request: DispatchRequest = strict_request(call, DISPATCH_TOOL, DISPATCH_FIELDS)?;
        if request.task.trim().is_empty() {
            return Err(format!("{DISPATCH_TOOL}: field `task` must not be empty"));
        }
        let background = request.background;
        let snapshot = context.runtime.dispatch_subagent(context, request)?;
        let content = to_content_json(DISPATCH_TOOL, &snapshot)?;
        if background {
            // The stable uid is the handle for this conversation: the completion arrives
            // as one ordinary inbox message addressed to this agent.
            Ok(ToolResult::background(call, snapshot.uid.clone(), content))
        } else {
            // The call itself succeeded; a failed sub-agent is data in the snapshot
            // (`status` + `error`), not a transport failure of this tool.
            Ok(ToolResult::ok(call, content))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FunctionCall;

    fn call(args: Value) -> ToolCall {
        ToolCall {
            id: "c1".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: DISPATCH_TOOL.into(),
                arguments: args.to_string(),
            },
        }
    }

    #[test]
    fn structural_pass_rejects_unknown_fields_without_echoing_them() {
        let error = strict_request::<DispatchRequest>(
            &call(json!({"task": "x", "prompt": "hunter2"})),
            DISPATCH_TOOL,
            DISPATCH_FIELDS,
        )
        .expect_err("prompt is not part of the new interface");
        assert!(error.contains("unknown field `prompt`"), "{error}");
        assert!(!error.contains("hunter2"), "values must stay out: {error}");
        assert!(error.contains("expected one of: task"), "{error}");
    }

    #[test]
    fn structural_pass_names_the_field_and_the_expected_type() {
        let wrong_type = strict_request::<DispatchRequest>(
            &call(json!({"task": "x", "background": "yes"})),
            DISPATCH_TOOL,
            DISPATCH_FIELDS,
        )
        .expect_err("background must be a boolean");
        assert!(
            wrong_type.contains("field `background` must be a boolean"),
            "{wrong_type}"
        );

        let missing =
            strict_request::<DispatchRequest>(&call(json!({})), DISPATCH_TOOL, DISPATCH_FIELDS)
                .expect_err("task is required");
        assert!(
            missing.contains("missing required field `task`"),
            "{missing}"
        );
    }

    #[test]
    fn dispatch_request_defaults_to_background() {
        let parsed: DispatchRequest = strict_request(
            &call(json!({"task": "do it", "name": "helper"})),
            DISPATCH_TOOL,
            DISPATCH_FIELDS,
        )
        .expect("a task-only call is valid");
        assert!(parsed.background, "background defaults to true");
        assert_eq!(parsed.name.as_deref(), Some("helper"));
        assert!(parsed.model.is_none() && parsed.approver.is_none());
    }
}

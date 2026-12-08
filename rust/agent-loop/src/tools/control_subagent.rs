//! Control side of the sub-agent protocol.
//!
//! One tool carries the four operations the model is allowed to ask for:
//!
//! * `cancel` — stop the current round; the stable uid survives.
//! * `send_message` — queue a follow-up. A completed agent resumes under the **same**
//!   stable uid with a new internal task; delivery defaults to `inbox` and only an
//!   explicit `interrupt` preempts an uncommitted model attempt.
//! * `approval` — answer a pending tool approval by id.
//! * `reroll` — start a fresh agent from a source record. It needs a uid, it cannot target
//!   a completed agent, and it always produces a **new** stable uid while the source
//!   record stays readable.
//!
//! Semantics live in the supervisor; this module validates the request shape and renders
//! the per-target results.

use crate::model::ToolCall;
use crate::outbox::OutboxPolicy;
use crate::subagent::{ApprovalDecision, ControlAction, ControlRequest, MessageDelivery};
use crate::tool::{Tool, ToolContext, ToolResult, ToolSchema};
use serde::Deserialize;
use serde_json::json;

use super::subagent::{choice, flag, strict_request, text, to_content_json, ArgField};

pub(super) const CONTROL_TOOL: &str = "control_sub_agent";

/// Wire names of [`ControlAction`], mirrored here so an unknown action is rejected with
/// the accepted values instead of a redacted serde message.
const ACTIONS: &[&str] = &["cancel", "send_message", "approval", "reroll"];
const DELIVERIES: &[&str] = &["inbox", "interrupt"];
const DECISIONS: &[&str] = &["approve", "deny"];

const CONTROL_FIELDS: &[ArgField] = &[
    text("uid", false),
    flag("all"),
    choice("action", true, ACTIONS),
    text("message", false),
    choice("delivery", false, DELIVERIES),
    text("approval_id", false),
    choice("decision", false, DECISIONS),
    text("reason", false),
];

/// Model-facing shape of one control request.
///
/// `all` is a tool-level affordance, not a supervisor concept: it makes the destructive
/// broadcast ("every direct child") explicit instead of the default when `uid` is absent.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlArgs {
    #[serde(default)]
    uid: Option<String>,
    #[serde(default)]
    all: bool,
    action: ControlAction,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    delivery: MessageDelivery,
    #[serde(default)]
    approval_id: Option<String>,
    #[serde(default)]
    decision: Option<ApprovalDecision>,
    #[serde(default)]
    reason: Option<String>,
}

impl ControlArgs {
    /// Check the per-action requirements the flat schema cannot express, then hand the
    /// supervisor a request with a single unambiguous target set.
    fn validate(self) -> Result<ControlRequest, String> {
        if self.uid.is_some() && self.all {
            return Err(format!("{CONTROL_TOOL}: pass `uid` or `all`, not both"));
        }
        // Reroll is defined per source agent, so it can never mean "reroll everything".
        if self.action == ControlAction::Reroll && self.all {
            return Err(format!(
                "{CONTROL_TOOL}: action `reroll` needs a single `uid`"
            ));
        }
        if self.action == ControlAction::Reroll && self.uid.is_none() {
            return Err(format!("{CONTROL_TOOL}: action `reroll` requires a `uid`"));
        }
        if self.uid.is_none() && !self.all {
            return Err(format!(
                "{CONTROL_TOOL}: supply `uid` for one sub-agent, or `all: true` to act on every direct child"
            ));
        }
        if self.uid.as_deref().is_some_and(|uid| uid.trim().is_empty()) {
            return Err(format!("{CONTROL_TOOL}: field `uid` must not be empty"));
        }
        if self.action == ControlAction::SendMessage {
            if self
                .message
                .as_deref()
                .is_none_or(|text| text.trim().is_empty())
            {
                return Err(format!(
                    "{CONTROL_TOOL}: action `send_message` requires a non-empty `message`"
                ));
            }
        } else if self.message.is_some() {
            return Err(format!(
                "{CONTROL_TOOL}: `message` only applies to `send_message`"
            ));
        }
        if self.action == ControlAction::Approval {
            if self.approval_id.is_none() || self.decision.is_none() {
                return Err(format!(
                    "{CONTROL_TOOL}: action `approval` requires `approval_id` and `decision`"
                ));
            }
        } else if self.approval_id.is_some() || self.decision.is_some() {
            return Err(format!(
                "{CONTROL_TOOL}: `approval_id` and `decision` only apply to `approval`"
            ));
        }
        Ok(ControlRequest {
            uid: self.uid,
            action: self.action,
            defer_start: false,
            message: self.message,
            delivery: self.delivery,
            approval_id: self.approval_id,
            decision: self.decision,
            reason: self.reason,
        })
    }
}

/// Act on sub-agents addressed by stable uid.
///
/// The answer is always a JSON array of per-target results, so a request that touches
/// several agents keeps every outcome visible: `uid`, `status`, `skipped`, `error`,
/// `task_uid` and `new_uid`.
pub struct ControlSubAgentTool;

impl Tool for ControlSubAgentTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: CONTROL_TOOL.into(),
            description: "Act on sub-agents by stable uid. Pass exactly one of `uid` (one \
                 conversation) or `all: true` (every direct child of this agent). Actions: \
                 cancel stops the current round and keeps the uid; send_message queues a \
                 follow-up and resumes a completed agent under the same uid; approval answers \
                 a pending tool approval; reroll starts a fresh agent from the source record \
                 and returns its new uid (single uid only). The reply is a JSON array of \
                 per-target results including skipped or failed targets."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "uid": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Stable sub-agent uid. Omit only when using `all`."
                    },
                    "all": {
                        "type": "boolean",
                        "default": false,
                        "description": "Act on every direct child of this agent. Cannot be combined with `uid`; not valid for reroll."
                    },
                    "action": {
                        "type": "string",
                        "enum": ACTIONS,
                        "description": "cancel | send_message | approval | reroll"
                    },
                    "message": {
                        "type": "string",
                        "description": "Required for send_message; rejected for other actions."
                    },
                    "delivery": {
                        "type": "string",
                        "enum": DELIVERIES,
                        "default": "inbox",
                        "description": "send_message only. inbox (default) queues the message; interrupt preempts an uncommitted model attempt."
                    },
                    "approval_id": {
                        "type": "string",
                        "description": "Required for approval, together with `decision`."
                    },
                    "decision": {
                        "type": "string",
                        "enum": DECISIONS,
                        "description": "Required for approval: approve or deny."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional human-readable reason recorded with any action."
                    }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        }
    }

    /// A control command is privileged: cancel, approval and reroll must act immediately,
    /// never behind queued tool work.
    fn outbox_policy(&self) -> OutboxPolicy {
        OutboxPolicy::Bypass
    }

    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let args: ControlArgs = strict_request(call, CONTROL_TOOL, CONTROL_FIELDS)?;
        let request = args.validate()?;
        let results =
            context
                .runtime
                .control_subagents(&context.session_id, &context.agent_id, request)?;
        Ok(ToolResult::ok(
            call,
            to_content_json(CONTROL_TOOL, &results)?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FunctionCall;
    use crate::subagent::{ApprovalDecision, MessageDelivery};
    use serde_json::Value;

    fn call(args: Value) -> ToolCall {
        ToolCall {
            id: "c1".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: CONTROL_TOOL.into(),
                arguments: args.to_string(),
            },
        }
    }

    fn parse(args: Value) -> Result<ControlRequest, String> {
        let args: ControlArgs = strict_request(&call(args), CONTROL_TOOL, CONTROL_FIELDS)?;
        args.validate()
    }

    #[test]
    fn control_request_uses_the_documented_wire_names() {
        let follow_up = parse(json!({"action": "send_message", "uid": "sub-1", "message": "go"}))
            .expect("a follow-up is valid");
        assert_eq!(follow_up.action, ControlAction::SendMessage);
        assert_eq!(follow_up.uid.as_deref(), Some("sub-1"));
        assert_eq!(
            follow_up.delivery,
            MessageDelivery::Inbox,
            "delivery defaults to inbox"
        );
        assert!(follow_up.decision.is_none());

        let interrupted = parse(json!({
            "action": "send_message",
            "uid": "sub-1",
            "message": "go",
            "delivery": "interrupt"
        }))
        .expect("interrupt is an accepted delivery");
        assert_eq!(interrupted.delivery, MessageDelivery::Interrupt);

        let approval = parse(json!({
            "action": "approval",
            "uid": "sub-1",
            "approval_id": "a1",
            "decision": "approve"
        }))
        .expect("an approval answer is valid");
        assert_eq!(approval.action, ControlAction::Approval);
        assert_eq!(approval.approval_id.as_deref(), Some("a1"));
        assert_eq!(approval.decision, Some(ApprovalDecision::Approve));
    }

    #[test]
    fn control_requires_exactly_one_target_set() {
        let broadcast = parse(json!({"action": "cancel", "all": true}))
            .expect("a broadcast is explicit, not the default");
        assert!(broadcast.uid.is_none());

        let neither = parse(json!({"action": "cancel"})).expect_err("no target is ambiguous");
        assert!(neither.contains("supply `uid`"), "{neither}");

        let both = parse(json!({"action": "cancel", "uid": "sub-1", "all": true}))
            .expect_err("uid and all are exclusive");
        assert!(both.contains("not both"), "{both}");

        let reroll_all = parse(json!({"action": "reroll", "all": true}))
            .expect_err("reroll is per source agent");
        assert!(reroll_all.contains("single `uid`"), "{reroll_all}");
    }

    #[test]
    fn control_checks_the_fields_each_action_needs() {
        let no_message = parse(json!({"action": "send_message", "uid": "sub-1"}))
            .expect_err("send_message needs text");
        assert!(no_message.contains("non-empty `message`"), "{no_message}");

        let stray_message = parse(json!({"action": "cancel", "uid": "sub-1", "message": "x"}))
            .expect_err("message only applies to send_message");
        assert!(stray_message.contains("only applies"), "{stray_message}");

        let no_decision = parse(json!({
            "action": "approval",
            "uid": "sub-1",
            "approval_id": "a1"
        }))
        .expect_err("approval needs both halves");
        assert!(no_decision.contains("`decision`"), "{no_decision}");

        let stray_decision = parse(json!({
            "action": "cancel",
            "uid": "sub-1",
            "decision": "deny"
        }))
        .expect_err("decision only applies to approval");
        assert!(stray_decision.contains("only apply"), "{stray_decision}");
    }

    #[test]
    fn control_request_rejects_unknown_actions_and_fields() {
        let bad_action = parse(json!({"action": "interrupt"}))
            .expect_err("interrupt is a delivery, not an action");
        assert!(
            bad_action.contains("must be one of: cancel, send_message, approval, reroll"),
            "{bad_action}"
        );

        let unknown = parse(json!({"action": "cancel", "hunter2": "x"}))
            .expect_err("unknown fields are rejected");
        assert!(unknown.contains("unknown field `hunter2`"), "{unknown}");
        assert!(
            !unknown.contains("\"x\""),
            "values must not be echoed: {unknown}"
        );
    }
}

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
use crate::subagent::{ControlAction, ControlRequest};
use crate::tool::{Tool, ToolContext, ToolResult, ToolSchema};
use serde_json::json;

use super::subagent::{choice, strict_request, text, to_content_json, ArgField};

pub(super) const CONTROL_TOOL: &str = "control_sub_agent";

/// Wire names of [`ControlAction`], mirrored here so an unknown action is rejected with
/// the accepted values instead of a redacted serde message.
const ACTIONS: &[&str] = &["cancel", "send_message", "approval", "reroll"];
const DELIVERIES: &[&str] = &["inbox", "interrupt"];
const DECISIONS: &[&str] = &["approve", "deny"];

const CONTROL_FIELDS: &[ArgField] = &[
    text("uid", false),
    choice("action", true, ACTIONS),
    text("message", false),
    choice("delivery", false, DELIVERIES),
    text("approval_id", false),
    choice("decision", false, DECISIONS),
    text("reason", false),
];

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
            description: "Act on a sub-agent by stable uid: cancel it, send it a message, answer its \
                 pending tool approval, or reroll it into a fresh agent. send_message defaults to \
                 inbox delivery (a completed agent resumes under the same uid); interrupt preempts \
                 only an uncommitted model attempt. reroll requires a uid, always returns a new uid \
                 in `new_uid`, and refuses a completed agent. The reply is a JSON array of per-target \
                 results including any skipped or failed target."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "uid": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Stable sub-agent uid to act on."
                    },
                    "action": {
                        "type": "string",
                        "enum": ACTIONS,
                        "description": "cancel | send_message | approval | reroll"
                    },
                    "message": {
                        "type": "string",
                        "description": "Text for send_message."
                    },
                    "delivery": {
                        "type": "string",
                        "enum": DELIVERIES,
                        "default": "inbox",
                        "description": "inbox (default) queues the message; interrupt preempts an uncommitted model attempt."
                    },
                    "approval_id": {
                        "type": "string",
                        "description": "Pending approval id for the approval action."
                    },
                    "decision": {
                        "type": "string",
                        "enum": DECISIONS,
                        "description": "approve or deny the pending approval."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional human-readable reason recorded with the action."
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
        let request: ControlRequest = strict_request(call, CONTROL_TOOL, CONTROL_FIELDS)?;
        if request
            .uid
            .as_deref()
            .is_some_and(|uid| uid.trim().is_empty())
        {
            return Err(format!("{CONTROL_TOOL}: field `uid` must not be empty"));
        }
        // Cheap shape check the supervisor also enforces: reroll is defined per source
        // agent, so a missing uid can never mean "reroll everything".
        if request.action == ControlAction::Reroll && request.uid.is_none() {
            return Err(format!("{CONTROL_TOOL}: action `reroll` requires a `uid`"));
        }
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
        strict_request(&call(args), CONTROL_TOOL, CONTROL_FIELDS)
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
            "approval_id": "a1",
            "decision": "approve"
        }))
        .expect("an approval answer is valid");
        assert_eq!(approval.action, ControlAction::Approval);
        assert_eq!(approval.approval_id.as_deref(), Some("a1"));
        assert_eq!(approval.decision, Some(ApprovalDecision::Approve));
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

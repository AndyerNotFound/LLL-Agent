//! Blocking read side for background work.
//!
//! Completion is normally delivered as one ordinary inbox message, so waiting is optional.
//! This tool exists for the two cases a message cannot cover:
//!
//! * the caller wants the answer **inside** the current step instead of at the next turn;
//! * the caller needs a *specific* round, whose inbox message a newer round may replace.
//!
//! Two targets are accepted and never confused:
//!
//! * `uid` — a stable sub-agent conversation. The wait ends when its current round reaches
//!   `Completed`, `Failure`, or `Canceled`.
//! * `task_uid` — one execution record (a background task, or one round of a sub-agent).
//!
//! Waiting never consumes inbox mail: a result is still delivered as a message, exactly as
//! if this tool had not been called. The call is a coordination step, so it does not hold a
//! tool permit; otherwise `max_tool_parallelism = 1` would deadlock a parent against
//! the child whose result it is waiting for.

use crate::model::ToolCall;
use crate::outbox::OutboxPolicy;
use crate::subagent::SubAgentStatus;
use crate::task::TaskState;
use crate::tool::{Tool, ToolContext, ToolResult, ToolSchema};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::thread;
use std::time::{Duration, Instant};

use super::subagent::{number, strict_request, text, to_content_json, ArgField};

pub(super) const WAIT_TOOL: &str = "wait_task";

const WAIT_FIELDS: &[ArgField] = &[
    text("uid", false),
    text("task_uid", false),
    number("timeout_ms"),
];

/// Cooperative wait bounds. A caller that needs longer simply calls the tool again; the
/// wait never runs past the caller's own deadline or cancellation either.
const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 300_000;
const POLL_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitArgs {
    #[serde(default)]
    uid: Option<String>,
    #[serde(default)]
    task_uid: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

/// One answer shape for both targets, and for a timeout.
///
/// `state` is the target's own vocabulary (`queued` / `running` / `completed` / ... for a
/// task record, `In pending` / `Completed` / ... for a conversation), so the caller never
/// has to guess which side answered.
#[derive(Serialize)]
struct WaitOutcome {
    uid: Option<String>,
    task_uid: Option<String>,
    state: String,
    completed: bool,
    timed_out: bool,
    /// True when the caller stopped waiting because it has a child approval to answer.
    awaiting_approval: bool,
    round: Option<u64>,
    result: String,
    error: Option<String>,
    /// Internal: the wait may stop. Never serialized.
    #[serde(skip)]
    terminal: bool,
}

/// Wait for one sub-agent round or one background task to finish.
pub struct WaitTaskTool;

impl Tool for WaitTaskTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: WAIT_TOOL.into(),
            description: "Wait until one piece of background work finishes, then return its \
                 record. Pass `uid` for a stable sub-agent conversation (its current round), or \
                 `task_uid` for one execution record (a background task or a single sub-agent \
                 round). Omit both is an error; supplying both checks that the round belongs to \
                 that conversation. `timeout_ms` defaults to 120000 and is capped at 300000; on \
                 timeout the current state is returned with timed_out=true and you may call \
                 again. Read-only: it never consumes the completion inbox message, and an \
                 in-progress round has no result yet. If a child approval addressed to this \
                 agent is pending, the wait yields immediately with awaiting_approval=true so \
                 the approval can be answered first."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "uid": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Stable sub-agent uid to wait on."
                    },
                    "task_uid": {
                        "type": "string",
                        "minLength": 1,
                        "description": "One execution record: a background task uid or a sub-agent round task uid."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_TIMEOUT_MS,
                        "default": DEFAULT_TIMEOUT_MS,
                        "description": "Upper bound on this call. 0 observes once and returns."
                    }
                },
                "required": [],
                "additionalProperties": false
            }),
        }
    }

    /// The wait itself is the work. Holding a tool permit here would starve the child it
    /// waits for, so a wait is a privileged coordination call, not a queue member.
    fn outbox_policy(&self) -> OutboxPolicy {
        OutboxPolicy::Bypass
    }

    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let args: WaitArgs = strict_request(call, WAIT_TOOL, WAIT_FIELDS)?;
        for (field, value) in [("uid", &args.uid), ("task_uid", &args.task_uid)] {
            if value.as_deref().is_some_and(|raw| raw.trim().is_empty()) {
                return Err(format!("{WAIT_TOOL}: field `{field}` must not be empty"));
            }
        }
        let uid = args.uid.as_deref().map(str::trim);
        let task_uid = args.task_uid.as_deref().map(str::trim);
        if uid.is_none() && task_uid.is_none() {
            return Err(format!(
                "{WAIT_TOOL}: supply `uid` for a sub-agent conversation or `task_uid` for one execution record"
            ));
        }
        let timeout = Duration::from_millis(
            args.timeout_ms
                .unwrap_or(DEFAULT_TIMEOUT_MS)
                .min(MAX_TIMEOUT_MS),
        );
        let deadline = Instant::now().checked_add(timeout);
        loop {
            let outcome = self.observe(context, uid, task_uid)?;
            if outcome.terminal {
                return Ok(ToolResult::ok(call, to_content_json(WAIT_TOOL, &outcome)?));
            }
            if context.cancellation.is_cancelled() {
                return Err(format!("{WAIT_TOOL}: cancelled while waiting"));
            }
            // A blocked caller cannot answer an approval addressed to it, so waiting longer
            // would only burn the timeout: yield with the current state and let the caller
            // run `control_sub_agent` first.
            if context
                .inbox
                .pending_feedback_for(&context.session_id, &context.agent_id)
                .iter()
                .any(|event| event.spec.source == "subagent.approval")
            {
                let outcome = WaitOutcome {
                    awaiting_approval: true,
                    ..outcome
                };
                return Ok(ToolResult::ok(call, to_content_json(WAIT_TOOL, &outcome)?));
            }
            let Some(deadline) = deadline else {
                return Ok(ToolResult::ok(call, to_content_json(WAIT_TOOL, &outcome)?));
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let timed_out = WaitOutcome {
                    timed_out: true,
                    ..outcome
                };
                return Ok(ToolResult::ok(
                    call,
                    to_content_json(WAIT_TOOL, &timed_out)?,
                ));
            }
            // Wake early enough to notice cancellation on the next pass.
            thread::sleep(remaining.min(POLL_INTERVAL));
        }
    }
}

impl WaitTaskTool {
    fn observe(
        &self,
        context: &ToolContext,
        uid: Option<&str>,
        task_uid: Option<&str>,
    ) -> Result<WaitOutcome, String> {
        match (uid, task_uid) {
            (None, Some(task_uid)) => self.observe_task(context, task_uid, None),
            (Some(uid), Some(task_uid)) => self.observe_task(context, task_uid, Some(uid)),
            (Some(uid), None) => self.observe_conversation(context, uid),
            (None, None) => unreachable!("validated before the wait"),
        }
    }

    fn observe_task(
        &self,
        context: &ToolContext,
        task_uid: &str,
        expected_uid: Option<&str>,
    ) -> Result<WaitOutcome, String> {
        let task = context
            .tasks
            .get(task_uid)
            .filter(|task| {
                task.session_id == context.session_id && task.parent_agent_id == context.agent_id
            })
            .ok_or_else(|| {
                format!("{WAIT_TOOL}: task not found or not accessible to this parent agent")
            })?;
        if let Some(expected) = expected_uid {
            // A background task has no conversation; only a round of the named sub-agent
            // satisfies a combined `uid` + `task_uid` request.
            let owner = task.agent_uid.clone().or_else(|| {
                context
                    .runtime
                    .query_subagent_round(&context.session_id, &context.agent_id, task_uid)
                    .ok()
                    .map(|round| round.uid)
            });
            if owner.as_deref() != Some(expected) {
                return Err(format!(
                    "{WAIT_TOOL}: `task_uid` does not belong to the supplied `uid`"
                ));
            }
        }
        Ok(WaitOutcome {
            uid: task.agent_uid.clone(),
            task_uid: Some(task.uid.clone()),
            state: task.state.as_str().into(),
            completed: task.state == TaskState::Completed,
            timed_out: false,
            awaiting_approval: false,
            round: context.runtime.subagent_round_number(
                &context.session_id,
                &context.agent_id,
                task_uid,
            ),
            result: task.result.clone(),
            error: task.error.clone(),
            terminal: task.state.is_terminal(),
        })
    }

    fn observe_conversation(
        &self,
        context: &ToolContext,
        uid: &str,
    ) -> Result<WaitOutcome, String> {
        let mut snapshots =
            context
                .runtime
                .query_subagents(&context.session_id, &context.agent_id, Some(uid))?;
        let snapshot = snapshots.pop().ok_or_else(|| {
            format!("{WAIT_TOOL}: sub-agent not found or not a direct child of this agent")
        })?;
        Ok(WaitOutcome {
            uid: Some(snapshot.uid),
            task_uid: snapshot.task_uid,
            state: snapshot.status.as_str().into(),
            completed: snapshot.status == SubAgentStatus::Completed,
            timed_out: false,
            awaiting_approval: false,
            round: (snapshot.round > 0).then_some(snapshot.round),
            result: snapshot.output,
            error: snapshot.error,
            terminal: snapshot.status.is_terminal(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FunctionCall;

    fn call(args: serde_json::Value) -> ToolCall {
        ToolCall {
            id: "w1".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: WAIT_TOOL.into(),
                arguments: args.to_string(),
            },
        }
    }

    #[test]
    fn a_wait_needs_exactly_one_target() {
        let parsed: WaitArgs =
            strict_request(&call(json!({"uid": "agent-1"})), WAIT_TOOL, WAIT_FIELDS)
                .expect("a conversation target is valid");
        assert_eq!(parsed.uid.as_deref(), Some("agent-1"));
        assert!(parsed.timeout_ms.is_none());

        let parsed: WaitArgs =
            strict_request(&call(json!({"task_uid": "sub-1"})), WAIT_TOOL, WAIT_FIELDS)
                .expect("a task target is valid");
        assert_eq!(parsed.task_uid.as_deref(), Some("sub-1"));

        let wrong = strict_request::<WaitArgs>(
            &call(json!({"uid": "agent-1", "timeout_ms": "soon"})),
            WAIT_TOOL,
            WAIT_FIELDS,
        )
        .expect_err("timeout_ms must be an integer");
        assert!(wrong.contains("must be a non-negative integer"), "{wrong}");
    }

    #[test]
    fn unknown_fields_are_rejected_without_echoing_values() {
        let error = strict_request::<WaitArgs>(
            &call(json!({"poll": "do-not-echo"})),
            WAIT_TOOL,
            WAIT_FIELDS,
        )
        .expect_err("unknown fields are rejected");
        assert!(error.contains("unknown field `poll`"), "{error}");
        assert!(!error.contains("do-not-echo"), "{error}");
    }

    #[test]
    fn the_wait_is_a_privileged_coordination_call() {
        assert_eq!(WaitTaskTool.outbox_policy(), OutboxPolicy::Bypass);
    }
}

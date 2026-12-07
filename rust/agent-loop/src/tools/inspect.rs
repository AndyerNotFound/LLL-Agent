//! One read tool for every piece of background work.
//!
//! Three older tools answered the same question with three different shapes:
//! `query_task` read an execution record as text, `query_sub_agent` read a conversation
//! snapshot as JSON, and `wait_task` blocked on either. They are one tool now, because
//! the two identities were never actually separate: a sub-agent round *is* a
//! `TaskKind::SubAgent` record, and `wait_task` already accepted both selectors.
//!
//! * `uid` — a stable sub-agent conversation, returned as the full snapshot;
//! * `task_uid` — one execution record (a background task, or one round of a sub-agent);
//! * neither — the direct children plus this session's background tasks.
//!
//! Without `wait_ms` the call answers at once. With it the call waits for a terminal
//! state, yields early when a child approval addressed to this agent is pending, and
//! returns the same record with `timed_out` set when the budget runs out.

use crate::inbox::TaskStatusUpdate;
use crate::model::ToolCall;
use crate::outbox::OutboxPolicy;
use crate::subagent::{SubAgentSnapshot, SubAgentStatus};
use crate::task::{TaskKind, TaskMode, TaskRecord, TaskState};
use crate::tool::{Tool, ToolContext, ToolResult, ToolSchema};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::thread;
use std::time::{Duration, Instant};

use super::subagent::{flag, number, strict_request, text, to_content_json, ArgField};

pub(super) const INSPECT_TOOL: &str = "inspect";

const FIELDS: &[ArgField] = &[
    text("uid", false),
    text("task_uid", false),
    number("wait_ms"),
    flag("consume_progress"),
];

/// A caller that needs longer simply asks again; one call never blocks past this.
const MAX_WAIT_MS: u64 = 300_000;
const POLL_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    #[serde(default)]
    uid: Option<String>,
    #[serde(default)]
    task_uid: Option<String>,
    #[serde(default)]
    wait_ms: Option<u64>,
    #[serde(default)]
    consume_progress: Option<bool>,
}

/// One consumed linear progress update.
#[derive(Clone, Serialize)]
struct Progress {
    revision: u64,
    state: String,
    note: Option<String>,
}

impl From<TaskStatusUpdate> for Progress {
    fn from(update: TaskStatusUpdate) -> Self {
        Self {
            revision: update.revision,
            state: update.state.as_str().to_string(),
            note: update.note,
        }
    }
}

/// The replaceable snapshot a `Poll` task publishes.
#[derive(Serialize)]
struct Snapshot {
    revision: u64,
    state: String,
    note: Option<String>,
}

/// One answer shape for all three targets and for a timeout.
///
/// The payload fields are the same objects the old tools returned, so nothing is lost by
/// merging them; the wait metadata is always present so a caller can branch on
/// `terminal`-independent flags without guessing which side answered.
#[derive(Serialize)]
struct Inspection {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<SubAgentSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task: Option<TaskRecord>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    sub_agents: Vec<SubAgentSnapshot>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tasks: Vec<TaskRecord>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    progress: Vec<Progress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot: Option<Snapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    round: Option<u64>,
    completed: bool,
    timed_out: bool,
    awaiting_approval: bool,
    /// Internal: the wait may stop. Never serialized.
    #[serde(skip)]
    terminal: bool,
}

impl Inspection {
    fn new(kind: &'static str) -> Self {
        Self {
            kind,
            agent: None,
            task: None,
            sub_agents: Vec::new(),
            tasks: Vec::new(),
            progress: Vec::new(),
            snapshot: None,
            round: None,
            completed: false,
            timed_out: false,
            awaiting_approval: false,
            terminal: false,
        }
    }
}

/// Read one piece of background work, optionally waiting for it.
pub struct InspectTool;

impl Tool for InspectTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: INSPECT_TOOL.into(),
            description: "Read one piece of background work. Pass `uid` for a sub-agent \
                 conversation (its full snapshot, including approvals and rounds) or \
                 `task_uid` for one execution record (a background task or a single \
                 sub-agent round). Omit both to list this agent's direct children and this \
                 session's background tasks. Without `wait_ms` the call answers at once; \
                 with it the call waits up to that many milliseconds for a terminal state \
                 and returns the same record, with `timed_out` set when the budget runs out. \
                 `consume_progress` (default true) drains a running linear task's progress \
                 feed. Read-only: the completion inbox message is never consumed, and an \
                 in-progress round has no result yet. If a child approval addressed to this \
                 agent is pending, the wait yields immediately with `awaiting_approval` so \
                 the approval can be answered first."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "uid": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Stable sub-agent uid. Omit to list every direct child."
                    },
                    "task_uid": {
                        "type": "string",
                        "minLength": 1,
                        "description": "One execution record: a background task uid or a sub-agent round task uid."
                    },
                    "wait_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_WAIT_MS,
                        "description": "Wait up to this long for a terminal state. Omit to answer at once; 0 observes once."
                    },
                    "consume_progress": {
                        "type": "boolean",
                        "default": true,
                        "description": "Drain the linear progress feed of a running task when reading it."
                    }
                },
                "required": [],
                "additionalProperties": false
            }),
        }
    }

    /// A wait is the work: holding a tool permit would starve the child it waits for, so
    /// only a call that asked to block bypasses the lane.
    fn outbox_policy_for(&self, call: &ToolCall) -> OutboxPolicy {
        let waits = call
            .parsed_arguments()
            .ok()
            .and_then(|args| args.get("wait_ms").and_then(serde_json::Value::as_u64))
            .is_some();
        if waits {
            OutboxPolicy::Bypass
        } else {
            OutboxPolicy::default()
        }
    }

    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let args: Args = strict_request(call, INSPECT_TOOL, FIELDS)?;
        for (field, value) in [("uid", &args.uid), ("task_uid", &args.task_uid)] {
            if value.as_deref().is_some_and(|raw| raw.trim().is_empty()) {
                return Err(format!("{INSPECT_TOOL}: field `{field}` must not be empty"));
            }
        }
        let uid = args.uid.as_deref().map(str::trim);
        let task_uid = args.task_uid.as_deref().map(str::trim);
        let consume = args.consume_progress.unwrap_or(true);
        if uid.is_none() && task_uid.is_none() {
            if args.wait_ms.is_some() {
                return Err(format!(
                    "{INSPECT_TOOL}: `wait_ms` needs a `uid` or `task_uid` to wait on"
                ));
            }
            let listing = self.list(context)?;
            return Ok(ToolResult::ok(
                call,
                to_content_json(INSPECT_TOOL, &listing)?,
            ));
        }
        let Some(wait_ms) = args.wait_ms else {
            let outcome = self.observe(context, uid, task_uid, consume)?;
            return Ok(ToolResult::ok(
                call,
                to_content_json(INSPECT_TOOL, &outcome)?,
            ));
        };
        let deadline =
            Instant::now().checked_add(Duration::from_millis(wait_ms.min(MAX_WAIT_MS)));
        // A wait must not drop what it drains: every intermediate observation contributes
        // its progress to the answer the caller finally sees.
        let mut drained: Vec<Progress> = Vec::new();
        loop {
            let mut outcome = self.observe(context, uid, task_uid, consume)?;
            drained.append(&mut outcome.progress);
            outcome.progress = drained.clone();
            if outcome.terminal {
                return Ok(ToolResult::ok(
                    call,
                    to_content_json(INSPECT_TOOL, &outcome)?,
                ));
            }
            if context.cancellation.is_cancelled() {
                return Err(format!("{INSPECT_TOOL}: cancelled while waiting"));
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
                outcome.awaiting_approval = true;
                return Ok(ToolResult::ok(
                    call,
                    to_content_json(INSPECT_TOOL, &outcome)?,
                ));
            }
            let Some(deadline) = deadline else {
                return Ok(ToolResult::ok(
                    call,
                    to_content_json(INSPECT_TOOL, &outcome)?,
                ));
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                outcome.timed_out = true;
                return Ok(ToolResult::ok(
                    call,
                    to_content_json(INSPECT_TOOL, &outcome)?,
                ));
            }
            // Wake early enough to notice cancellation on the next pass.
            thread::sleep(remaining.min(POLL_INTERVAL));
        }
    }
}

impl InspectTool {
    fn list(&self, context: &ToolContext) -> Result<Inspection, String> {
        let mut inspection = Inspection::new("list");
        inspection.sub_agents =
            context
                .runtime
                .query_subagents(&context.session_id, &context.agent_id, None)?;
        // Sub-agent rounds are listed under their conversation, not twice.
        inspection.tasks = context
            .tasks
            .of_session(&context.session_id)
            .into_iter()
            .filter(|task| {
                task.parent_agent_id == context.agent_id && task.kind == TaskKind::Background
            })
            .collect();
        Ok(inspection)
    }

    fn observe(
        &self,
        context: &ToolContext,
        uid: Option<&str>,
        task_uid: Option<&str>,
        consume: bool,
    ) -> Result<Inspection, String> {
        match (uid, task_uid) {
            (None, Some(task_uid)) => self.task(context, task_uid, None, consume),
            (Some(uid), Some(task_uid)) => self.task(context, task_uid, Some(uid), consume),
            (Some(uid), None) => self.agent(context, uid),
            (None, None) => unreachable!("validated before the wait"),
        }
    }

    fn agent(&self, context: &ToolContext, uid: &str) -> Result<Inspection, String> {
        let mut snapshots =
            context
                .runtime
                .query_subagents(&context.session_id, &context.agent_id, Some(uid))?;
        let snapshot = snapshots.pop().ok_or_else(|| {
            format!("{INSPECT_TOOL}: sub-agent not found or not a direct child of this agent")
        })?;
        let mut inspection = Inspection::new("agent");
        inspection.terminal = snapshot.status.is_terminal();
        inspection.completed = snapshot.status == SubAgentStatus::Completed;
        inspection.round = (snapshot.round > 0).then_some(snapshot.round);
        inspection.agent = Some(snapshot);
        Ok(inspection)
    }

    fn task(
        &self,
        context: &ToolContext,
        task_uid: &str,
        expected_uid: Option<&str>,
        consume: bool,
    ) -> Result<Inspection, String> {
        let task = context
            .tasks
            .get(task_uid)
            .filter(|task| {
                task.session_id == context.session_id
                    && task.parent_agent_id == context.agent_id
            })
            .ok_or_else(|| {
                format!("{INSPECT_TOOL}: task not found or not accessible to this parent agent")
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
                    "{INSPECT_TOOL}: `task_uid` does not belong to the supplied `uid`"
                ));
            }
        }
        let mut inspection = Inspection::new("task");
        inspection.terminal = task.state.is_terminal();
        inspection.completed = task.state == TaskState::Completed;
        inspection.round = context.runtime.subagent_round_number(
            &context.session_id,
            &context.agent_id,
            task_uid,
        );
        match task.mode {
            TaskMode::Poll => {
                if let Some(snapshot) =
                    context
                        .inbox
                        .latest_for(task_uid, &context.session_id, &context.agent_id)
                {
                    inspection.snapshot = Some(Snapshot {
                        revision: snapshot.revision,
                        state: snapshot.state.as_str().to_string(),
                        note: task.notes.last().cloned(),
                    });
                }
            }
            TaskMode::Linear => {
                if !task.is_done() {
                    let updates = if consume {
                        context.inbox.drain_status_for_task(
                            task_uid,
                            &context.session_id,
                            &context.agent_id,
                        )
                    } else {
                        Vec::new()
                    };
                    inspection.progress = updates.into_iter().map(Progress::from).collect();
                }
            }
        }
        inspection.task = Some(task);
        Ok(inspection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FunctionCall;

    fn call(args: serde_json::Value) -> ToolCall {
        ToolCall {
            id: "i1".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: INSPECT_TOOL.into(),
                arguments: args.to_string(),
            },
        }
    }

    #[test]
    fn a_wait_needs_exactly_one_target() {
        let parsed: Args = strict_request(&call(json!({"uid": "agent-1"})), INSPECT_TOOL, FIELDS)
            .expect("a conversation target is valid");
        assert_eq!(parsed.uid.as_deref(), Some("agent-1"));
        assert!(parsed.wait_ms.is_none());

        let parsed: Args =
            strict_request(&call(json!({"task_uid": "sub-1"})), INSPECT_TOOL, FIELDS)
                .expect("a task target is valid");
        assert_eq!(parsed.task_uid.as_deref(), Some("sub-1"));

        let wrong = strict_request::<Args>(
            &call(json!({"uid": "agent-1", "wait_ms": "soon"})),
            INSPECT_TOOL,
            FIELDS,
        )
        .expect_err("wait_ms must be an integer");
        assert!(wrong.contains("must be a non-negative integer"), "{wrong}");
    }

    #[test]
    fn unknown_fields_are_rejected_without_echoing_values() {
        let error = strict_request::<Args>(
            &call(json!({"poll": "do-not-echo"})),
            INSPECT_TOOL,
            FIELDS,
        )
        .expect_err("unknown fields are rejected");
        assert!(error.contains("unknown field `poll`"), "{error}");
        assert!(!error.contains("do-not-echo"), "{error}");
    }

    #[test]
    fn only_a_waiting_call_bypasses_the_tool_lane() {
        assert_eq!(
            InspectTool.outbox_policy_for(&call(json!({"uid": "agent-1"}))),
            OutboxPolicy::default()
        );
        assert_eq!(
            InspectTool.outbox_policy_for(&call(json!({"uid": "agent-1", "wait_ms": 5}))),
            OutboxPolicy::Bypass
        );
        assert_eq!(
            InspectTool.outbox_policy_for(&call(json!({"uid": "agent-1", "wait_ms": 0}))),
            OutboxPolicy::Bypass
        );
    }
}

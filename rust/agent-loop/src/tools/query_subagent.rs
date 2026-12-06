//! Read side of the sub-agent protocol.
//!
//! Unlike [`QueryTaskTool`](super::QueryTaskTool), which reads generic background tasks by
//! task uid, this tool reads *sub-agent conversations* by stable agent uid. A generic task
//! uid is not accepted here and a sub-agent uid is not accepted by `query_task`: the two
//! identities are never aliased.
//!
//! One task uid *is* accepted: `task_uid` names a single execution round of a child, which
//! is how a model reads a result whose inbox message a later round replaced.

use crate::model::ToolCall;
use crate::tool::{Tool, ToolContext, ToolResult, ToolSchema};
use serde::Deserialize;
use serde_json::json;

use super::subagent::{strict_request, text, to_content_json, ArgField};

pub(super) const QUERY_TOOL: &str = "query_sub_agent";

const QUERY_FIELDS: &[ArgField] = &[text("uid", false), text("task_uid", false)];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryArgs {
    #[serde(default)]
    uid: Option<String>,
    #[serde(default)]
    task_uid: Option<String>,
}

/// Inspect the direct sub-agents of the calling agent in this session.
///
/// Without `uid` the answer is a JSON array of snapshots (empty when nothing was
/// dispatched). With `uid` the answer is that one snapshot object. With `task_uid` the
/// answer is the immutable record of one round. Reading never consumes the completion
/// message: the answer still arrives in the inbox.
pub struct QuerySubAgentTool;

impl Tool for QuerySubAgentTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: QUERY_TOOL.into(),
            description: "Read sub-agents started by this agent in this session. Omit uid to list \
                 direct children as a JSON array; pass a stable uid to get exactly that one as a \
                 JSON object; pass task_uid to read the immutable record of one execution round. \
                 Read-only: it does not consume the completion message, and the snapshot shows \
                 status (In pending / Completed / Failure / Canceled), output, error, approvals, \
                 every round's task_uid, and the internal task_uid of the current round. An \
                 in-progress round has no returnable output."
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
                        "description": "Task uid of one execution round of a direct child."
                    }
                },
                "required": [],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let args: QueryArgs = strict_request(call, QUERY_TOOL, QUERY_FIELDS)?;
        for (field, value) in [("uid", &args.uid), ("task_uid", &args.task_uid)] {
            if value.as_deref().is_some_and(|raw| raw.trim().is_empty()) {
                return Err(format!("{QUERY_TOOL}: field `{field}` must not be empty"));
            }
        }
        let uid = args.uid.as_deref().map(str::trim);
        let task_uid = args.task_uid.as_deref().map(str::trim);
        if let Some(task_uid) = task_uid {
            let round = context.runtime.query_subagent_round(
                &context.session_id,
                &context.agent_id,
                task_uid,
            )?;
            if uid.is_some_and(|uid| uid != round.uid.as_str()) {
                return Err(format!(
                    "{QUERY_TOOL}: `task_uid` does not belong to the supplied `uid`"
                ));
            }
            return Ok(ToolResult::ok(call, to_content_json(QUERY_TOOL, &round)?));
        }
        let snapshots =
            context
                .runtime
                .query_subagents(&context.session_id, &context.agent_id, uid)?;
        let content = match uid {
            Some(_) => {
                let snapshot = snapshots.into_iter().next().ok_or_else(|| {
                    format!("{QUERY_TOOL}: sub-agent not found or not a direct child of this agent")
                })?;
                to_content_json(QUERY_TOOL, &snapshot)?
            }
            None => to_content_json(QUERY_TOOL, &snapshots)?,
        };
        Ok(ToolResult::ok(call, content))
    }
}

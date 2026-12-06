//! Read side of the sub-agent protocol.
//!
//! Unlike [`QueryTaskTool`](super::QueryTaskTool), which reads generic background tasks by
//! task uid, this tool reads *sub-agent conversations* by stable agent uid. A generic task
//! uid is not accepted here and a sub-agent uid is not accepted by `query_task`: the two
//! identities are never aliased.

use crate::model::ToolCall;
use crate::tool::{Tool, ToolContext, ToolResult, ToolSchema};
use serde::Deserialize;
use serde_json::json;

use super::subagent::{strict_request, text, to_content_json, ArgField};

pub(super) const QUERY_TOOL: &str = "query_sub_agent";

const QUERY_FIELDS: &[ArgField] = &[text("uid", false)];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryArgs {
    #[serde(default)]
    uid: Option<String>,
}

/// Inspect the direct sub-agents of the calling agent in this session.
///
/// Without `uid` the answer is a JSON array of snapshots (empty when nothing was
/// dispatched). With `uid` the answer is that one snapshot object. Reading never consumes
/// the completion message: the answer still arrives in the inbox.
pub struct QuerySubAgentTool;

impl Tool for QuerySubAgentTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: QUERY_TOOL.into(),
            description: "Read sub-agents started by this agent in this session. Omit uid to list \
                 direct children as a JSON array; pass a stable uid to get exactly that one as a \
                 JSON object. Read-only: it does not consume the completion message, and the \
                 snapshot shows status (In pending / Completed / Failure / Canceled), output, \
                 error, approvals and the internal task_uid of the current round."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "uid": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Stable sub-agent uid. Omit to list every direct child."
                    }
                },
                "required": [],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let args: QueryArgs = strict_request(call, QUERY_TOOL, QUERY_FIELDS)?;
        let uid = args.uid.as_deref();
        if uid.is_some_and(|raw| raw.trim().is_empty()) {
            return Err(format!("{QUERY_TOOL}: field `uid` must not be empty"));
        }
        let uid = uid.map(str::trim);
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

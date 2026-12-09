use crate::model::ToolCall;
use crate::task_list::{TaskDraft, TaskListError, TaskListView, TASK_LIST_TOOL};
use crate::tool::{Tool, ToolContext, ToolResult, ToolSchema};
use serde::Deserialize;
use serde_json::{json, Value};

/// Model-facing tool for replacing one conversation's task list.
///
/// The call is a full replacement guarded by the revision the model last observed.
/// A user can change a status from the CLI at any time; the stale model then receives
/// a revision conflict with the current list instead of silently overwriting it.
pub struct UpdateTaskListTool;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateTaskListArgs {
    revision: u64,
    tasks: Vec<TaskDraft>,
    #[serde(default)]
    remind_every: Option<u32>,
}

impl UpdateTaskListTool {
    fn condition_schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "tool": {
                    "type": "string",
                    "maxLength": 128,
                    "description": "Exact tool name, or * to match any tool."
                },
                "status": {
                    "type": "string",
                    "enum": ["ok", "error", "any"],
                    "default": "ok"
                },
                "output_contains": {
                    "type": "string",
                    "maxLength": 512,
                    "description": "Case-sensitive substring of the raw tool result body."
                },
                "min_count": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 1000,
                    "default": 1
                }
            },
            "required": ["tool"],
            "additionalProperties": false
        })
    }

    fn criterion_schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "all": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 16,
                    "items": Self::condition_schema()
                },
                "any": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 16,
                    "items": Self::condition_schema()
                }
            },
            "additionalProperties": false
        })
    }
}

impl Tool for UpdateTaskListTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: TASK_LIST_TOOL.into(),
            description: concat!(
                "Replace this conversation's task list and return the current one. Send ",
                "the complete list plus the `revision` you last observed; use 0 for a new ",
                "list. A stale revision returns the current list instead of overwriting a ",
                "user's edit. Statuses: waiting, in_progress, completed, cancelled. ",
                "`completion.mode=auto` derives completion from tool results observed ",
                "after the task started (one all/any group of conditions; this tool's own ",
                "result never matches). `remind_every` repeats in_progress tasks every N ",
                "model steps (default 3, 0 disables); omit it to keep the current value."
            )
            .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "revision": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Revision this list was read from; 0 for a new list."
                    },
                    "tasks": {
                        "type": "array",
                        "maxItems": 128,
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": {
                                    "type": "string",
                                    "maxLength": 64,
                                    "description": "Stable task id: ASCII letters, digits, '.', '_' or '-'."
                                },
                                "content": {
                                    "type": "string",
                                    "maxLength": 2000,
                                    "description": "What to do, in the user's language."
                                },
                                "status": {
                                    "type": "string",
                                    "enum": ["waiting", "in_progress", "completed", "cancelled"],
                                    "description": "Changing this to completed is the manual way to finish a task."
                                },
                                "completion": {
                                    "type": "object",
                                    "description": "Omit for manual completion. mode=auto derives the status from tool results.",
                                    "properties": {
                                        "mode": {
                                            "type": "string",
                                            "enum": ["manual", "auto"],
                                            "description": "manual: only a status change completes it. auto: the criterion decides."
                                        },
                                        "criterion": Self::criterion_schema()
                                    },
                                    "required": ["mode"],
                                    "additionalProperties": false
                                }
                            },
                            "required": ["id", "content", "status"],
                            "additionalProperties": false
                        }
                    },
                    "remind_every": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 1000,
                        "description": "Model steps between reminders. 0 disables repeated reminders; omit to keep the current value."
                    }
                },
                "required": ["revision", "tasks"],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        // The parsed form omits the framework's result selector, which is not a field of
        // this tool and would otherwise trip `deny_unknown_fields`.
        let args: UpdateTaskListArgs = call
            .parsed_arguments()
            .and_then(|arguments| {
                serde_json::from_value(arguments).map_err(|error| error.to_string())
            })
            .map_err(|_| "invalid update_task_list arguments".to_string())?;
        let slot = context
            .runtime
            .task_list_slot(&context.session_id, &context.agent_id);
        match context.runtime.task_lists().update(
            &slot,
            args.revision,
            args.tasks,
            args.remind_every,
        ) {
            Ok(view) => Ok(ToolResult::ok(call, render_view(&view))),
            Err(TaskListError::Conflict(view)) => Ok(ToolResult::err(
                call,
                format!(
                    "revision conflict: expected {} but the current revision is {}.\n{}",
                    args.revision,
                    view.revision,
                    render_view(&view)
                ),
            )),
            Err(error) => Ok(ToolResult::err(call, error.to_string())),
        }
    }
}

fn render_view(view: &TaskListView) -> String {
    view.render_text()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::Tool;

    #[test]
    fn schema_names_the_four_states_and_both_completion_modes() {
        let schema = UpdateTaskListTool.schema();
        assert_eq!(schema.name, TASK_LIST_TOOL);
        let text = schema.parameters.to_string();
        for expected in [
            "waiting",
            "in_progress",
            "completed",
            "cancelled",
            "manual",
            "auto",
            "revision",
            "remind_every",
        ] {
            assert!(text.contains(expected), "schema is missing {expected}");
        }
    }
}

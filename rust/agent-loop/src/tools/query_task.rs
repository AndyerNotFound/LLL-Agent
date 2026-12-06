use crate::model::ToolCall;
use crate::task::{TaskMode, TaskRecord};
use crate::tool::{Tool, ToolContext, ToolResult, ToolSchema};
use serde_json::{json, Value};

/// Read-side counterpart of the background dispatcher.
///
/// This is the only place where a parent observes a task that is still running:
///
/// * `poll` — the answer is the replaceable snapshot, so repeated queries see the newest
///   progress and nothing is consumed.
/// * `linear` — the answer is the live record, and any queued status updates addressed to
///   this parent are returned alongside it and removed from the feed.
pub struct QueryTaskTool;
impl Tool for QueryTaskTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "query_task".into(),
            description:
                "Query a task dispatched by this parent agent, or list this session's tasks".into(),
            parameters: json!({"type":"object","properties":{"task_uid":{"type":"string"},"consume_progress":{"type":"boolean","default":true}},"required":[]}),
        }
    }

    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let args = call.parsed_arguments().map_err(|error| error.to_string())?;
        let uid = args
            .get("task_uid")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if uid.is_empty() {
            return Ok(ToolResult::ok(call, self.list_session_tasks(context)));
        }
        let Some(task) = context.tasks.get(uid) else {
            return Err(format!("task not found: {uid}"));
        };
        if task.session_id != context.session_id || task.parent_agent_id != context.agent_id {
            return Err("task not found or not accessible to this parent agent".into());
        }
        let consume = args
            .get("consume_progress")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let mut output = self.render_record(&task);
        match task.mode {
            TaskMode::Poll => {
                if let Some(snapshot) =
                    context
                        .inbox
                        .latest_for(uid, &context.session_id, &context.agent_id)
                {
                    output.push_str(&format!(
                        "\nSnapshot revision: {}\nSnapshot status: {}",
                        snapshot.revision,
                        snapshot.state.as_str()
                    ));
                    if let Some(note) = task.notes.last() {
                        output.push_str(&format!("\nLatest progress: {note}"));
                    }
                }
            }
            TaskMode::Linear => {
                if task.is_done() {
                    output.push_str("\nProgress feed: superseded by the completion message");
                } else {
                    let updates = if consume {
                        context.inbox.drain_status_for_task(
                            uid,
                            &context.session_id,
                            &context.agent_id,
                        )
                    } else {
                        Vec::new()
                    };
                    output.push_str(&format!("\nProgress updates returned: {}", updates.len()));
                    for update in updates {
                        output.push_str(&format!(
                            "\n- revision {} status {}",
                            update.revision,
                            update.state.as_str()
                        ));
                        if let Some(note) = update.note.as_deref() {
                            output.push_str(&format!(" progress: {note}"));
                        }
                    }
                    if let Some(note) = task.notes.last() {
                        output.push_str(&format!("\nLatest progress: {note}"));
                    }
                }
            }
        }
        Ok(ToolResult::ok(call, output))
    }
}

impl QueryTaskTool {
    fn list_session_tasks(&self, context: &ToolContext) -> String {
        let tasks: Vec<TaskRecord> = context
            .tasks
            .of_session(&context.session_id)
            .into_iter()
            .filter(|task| task.parent_agent_id == context.agent_id)
            .collect();
        if tasks.is_empty() {
            return "No task records in this session.".into();
        }
        tasks
            .into_iter()
            .map(|task| {
                format!(
                    "- {} [{}] {} mode={} status={} {}",
                    task.uid,
                    task.kind.as_str(),
                    task.label,
                    task.mode.as_str(),
                    task.state.as_str(),
                    if task.is_done() {
                        "finished"
                    } else {
                        "running"
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn render_record(&self, task: &TaskRecord) -> String {
        let mut output = format!(
            "Task {}\nKind: {}\nMode: {}\nStatus: {}\nRevision: {}\nLabel: {}\nIdempotency key: {}",
            task.uid,
            task.kind.as_str(),
            task.mode.as_str(),
            task.state.as_str(),
            task.revision,
            task.label,
            if task.idempotency_key.is_empty() {
                "-"
            } else {
                task.idempotency_key.as_str()
            }
        );
        output.push_str(&format!("\nFinished: {}", task.is_done()));
        if let Some(error) = task.error.as_deref() {
            output.push_str(&format!("\nError: {error}"));
        }
        if !task.result.is_empty() {
            output.push_str(&format!("\nResult: {}", task.result));
        }
        output
    }
}

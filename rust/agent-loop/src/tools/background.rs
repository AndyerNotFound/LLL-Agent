use crate::model::ToolCall;
use crate::task::{TaskKind, TaskState};
use crate::tool::{Tool, ToolContext, ToolExecutionMode, ToolResult, ToolSchema};
use serde_json::{json, Value};
use std::thread;
use std::time::Duration;

/// Demonstrates both background shapes on the same tool.
///
/// Demo-only: no product entry point registers it. It exists so the demo binary and the
/// routing tests can exercise a producer of `TaskKind::Background` work next to the
/// sub-agent protocol; MCP is the only product path that dispatches generic background
/// tasks.
///
/// `mode: poll` keeps one replaceable snapshot the parent pulls on demand;
/// `mode: linear` pushes each slice of progress to the parent status feed. Either way the
/// final result is one ordinary inbox message.
pub struct BackgroundTaskTool;
impl Tool for BackgroundTaskTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "demo_background".into(),
            description: "Demo: run simulated work asynchronously and return a task_uid. Poll mode publishes a replaceable progress snapshot; linear mode pushes in-flight progress updates and only enters the inbox when terminal.".into(),
            parameters: json!({"type":"object","properties":{"label":{"type":"string"},"millis":{"type":"integer"},"mode":{"type":"string","enum":["poll","linear"],"default":"poll"}},"required":["label"]}),
        }
    }

    fn execution_mode(&self, call: &ToolCall) -> Result<ToolExecutionMode, String> {
        let args = call.parsed_arguments()?;
        match args.get("mode").and_then(Value::as_str).unwrap_or("poll") {
            "poll" => Ok(ToolExecutionMode::BackgroundPoll),
            "linear" => Ok(ToolExecutionMode::BackgroundLinear),
            other => Err(format!("mode must be poll or linear, got {other}")),
        }
    }

    fn task_kind(&self) -> TaskKind {
        TaskKind::Background
    }

    fn execute_background(
        &self,
        _context: &ToolContext,
        call: &ToolCall,
        task: crate::TaskHandle,
    ) -> Result<String, String> {
        let args = call.parsed_arguments()?;
        let label = args
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("task")
            .to_string();
        let millis = args
            .get("millis")
            .and_then(Value::as_u64)
            .unwrap_or(500)
            .min(86_400_000);
        let mut remaining = millis;
        while remaining > 0 {
            if task.is_cancelled() {
                return Err("cancelled".into());
            }
            let slice = remaining.min(100);
            thread::sleep(Duration::from_millis(slice));
            remaining -= slice;
            // Each note advances the task revision, which is what makes a poll snapshot
            // refresh and a linear progress update fire.
            task.update(
                TaskState::Running,
                format!("running: {remaining}ms remaining"),
                Some(format!("remaining {remaining}ms")),
            );
        }
        Ok(format!("Background task [{label}] completed in {millis}ms"))
    }

    fn execute(&self, _context: &ToolContext, _call: &ToolCall) -> Result<ToolResult, String> {
        unreachable!("background tools are executed by the task worker")
    }
}

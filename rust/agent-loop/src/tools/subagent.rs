use crate::model::ToolCall;
use crate::task::{TaskKind, TaskState};
use crate::tool::{Tool, ToolContext, ToolExecutionMode, ToolResult, ToolSchema};
use serde_json::{json, Value};

/// Delegation tool.
///
/// A foreground sub-agent runs inline and its answer is the tool result of this step.
/// A background sub-agent is a *poll* task: the parent gets a UID back, reads progress
/// through `query_task`, and receives exactly one ordinary message when the child loop
/// finishes.
pub struct SubAgentTool;
impl Tool for SubAgentTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "dispatch_sub_agent".into(),
            description: "Delegate a task to a sub-agent. Foreground waits and returns the result directly; background returns task_uid and sends one ordinary completion message.".into(),
            parameters: json!({"type":"object","properties":{"prompt":{"type":"string"},"name":{"type":"string"},"foreground":{"type":"boolean","default":true}},"required":["prompt"]}),
        }
    }

    fn execution_mode(&self, call: &ToolCall) -> Result<ToolExecutionMode, String> {
        let args = call.parsed_arguments()?;
        if args
            .get("foreground")
            .and_then(Value::as_bool)
            .unwrap_or(true)
        {
            Ok(ToolExecutionMode::Foreground)
        } else {
            Ok(ToolExecutionMode::BackgroundPoll)
        }
    }

    fn task_kind(&self) -> TaskKind {
        TaskKind::SubAgent
    }

    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let args = call.parsed_arguments()?;
        let prompt = args
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if prompt.is_empty() {
            return Err("prompt cannot be empty".into());
        }
        if !args
            .get("foreground")
            .and_then(Value::as_bool)
            .unwrap_or(true)
        {
            return Err(
                "background sub-agent execution must be routed through the task loop".into(),
            );
        }
        if context.depth + 1 >= context.config.max_agent_depth {
            return Err(format!(
                "maximum agent depth {} reached",
                context.config.max_agent_depth
            ));
        }
        let agent_id = format!("sub-fg-{}", context.tasks.next_uid("run"));
        // Inherit the parent's cancellation so aborting the parent also stops the child.
        let mut child = context.runtime.new_loop_with_cancellation(
            context.session_id.clone(),
            agent_id.clone(),
            context.depth + 1,
            true,
            context.cancellation.child(),
        );
        child.set_system_prompt("You are a delegated sub-agent. Complete only the assigned task.");
        let result = child.run(Some(prompt));
        match result.status {
            crate::agent_loop::RunStatus::Completed | crate::agent_loop::RunStatus::MaxSteps => {
                Ok(ToolResult::ok(
                    call,
                    format!(
                        "[Sub-agent {} {:?}]\n{}",
                        result.agent_id, result.status, result.output
                    ),
                ))
            }
            _ => Err(format!(
                "sub-agent failed: {}",
                result
                    .error
                    .unwrap_or_else(|| format!("{:?}", result.status))
            )),
        }
    }

    fn execute_background(
        &self,
        context: &ToolContext,
        call: &ToolCall,
        task: crate::TaskHandle,
    ) -> Result<String, String> {
        let args = call.parsed_arguments()?;
        let prompt = args
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if prompt.is_empty() {
            return Err("prompt cannot be empty".into());
        }
        if context.depth + 1 >= context.config.max_agent_depth {
            return Err(format!(
                "maximum agent depth {} reached",
                context.config.max_agent_depth
            ));
        }
        task.update(
            TaskState::Running,
            "sub-agent started",
            Some("sub-agent started".into()),
        );
        let agent_id = format!("sub-bg-{}", task.uid());
        // Link the child to the task token: cancelling the task stops the child loop.
        let mut child = context.runtime.new_loop_with_cancellation(
            context.session_id.clone(),
            agent_id,
            context.depth + 1,
            false,
            task.cancellation_token().child(),
        );
        child.set_system_prompt("You are a delegated sub-agent. Complete only the assigned task.");
        let result = child.run(Some(prompt));
        match result.status {
            crate::agent_loop::RunStatus::Completed => Ok(result.output),
            crate::agent_loop::RunStatus::MaxSteps => {
                Err("sub-agent reached the maximum number of steps".into())
            }
            _ => Err(result
                .error
                .unwrap_or_else(|| format!("sub-agent ended with {:?}", result.status))),
        }
    }
}

//! Host-owned tools, executed across the bridge.
//!
//! A [`HostTool`] is a real [`crate::tool::Tool`]: the loop's approval order,
//! parallel scheduling, cancellation and result rendering all apply unchanged.
//! Only the body differs — it forwards the call and blocks for the answer.
//!
//! # Why this shape
//!
//! The alternative is a second execution path ("if the tool is a host tool, ask
//! the host instead"). That path would have to re-implement approval, the
//! parallel read-only batch, cancellation propagation and error rendering, and
//! the two would drift. Registering a proxy keeps one path.

use super::channel::{Channel, ChannelError};
use super::protocol::{BridgeFrame, HostAnswer, HostToolSpec, ToolRequest};
use crate::model::ToolCall;
use crate::tool::{Tool, ToolContext, ToolResult, ToolSchema};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Default deadline for one host tool call, when the session does not set one.
///
/// Public because the session needs the same number when it builds the handler
/// and the tests need a value that is not a magic constant.
pub const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_secs(600);

/// One tool whose body runs in the host process.
pub struct HostTool {
    spec: HostToolSpec,
    channel: Arc<Channel>,
    timeout: Duration,
    sequence: AtomicU64,
}

impl HostTool {
    pub fn new(spec: HostToolSpec, channel: Arc<Channel>, timeout: Duration) -> Self {
        Self {
            spec,
            channel,
            timeout,
            sequence: AtomicU64::new(1),
        }
    }

    /// The model-facing name, also used as the registry key.
    pub fn name(&self) -> &str {
        &self.spec.name
    }

    /// The frame this tool sends for one call.
    ///
    /// `arguments` are already stripped of the framework's `result_selector`; the selector
    /// travels beside them so the host can answer with the unfiltered result while the
    /// requesting side narrows it to the selection.
    fn build_request(
        &self,
        context: &ToolContext,
        call: &ToolCall,
        arguments: Value,
        id: String,
    ) -> ToolRequest {
        ToolRequest {
            id,
            model: context.config.model.clone(),
            agent_uid: context.agent_id.clone(),
            depth: context.depth,
            call_id: call.id.clone(),
            name: self.spec.name.clone(),
            arguments,
            result_selector: call.result_selector(),
            timeout_millis: self.timeout.as_millis() as u64,
        }
    }
}

impl Tool for HostTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.spec.name.clone(),
            description: self.spec.description.clone(),
            parameters: self.spec.parameters.clone(),
        }
    }

    fn requires_approval(&self) -> bool {
        self.spec.requires_approval
    }

    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let arguments = call.parsed_arguments()?;
        if context.cancellation.is_cancelled() {
            return Ok(ToolResult::err(
                call,
                "tool call cancelled before it started",
            ));
        }
        let id = format!(
            "tool-{}-{}",
            self.spec.name,
            self.sequence.fetch_add(1, Ordering::Relaxed)
        );
        let frame =
            BridgeFrame::ToolRequest(self.build_request(context, call, arguments, id.clone()));
        match self.channel.request_with_timeout(
            &frame,
            &id,
            self.timeout + Duration::from_secs(5),
            |_| {},
        ) {
            Ok(HostAnswer::ToolReply(reply)) => Ok(if reply.error {
                ToolResult::err(call, reply.content)
            } else {
                ToolResult::ok(call, reply.content)
            }),
            Ok(_) => Err(format!(
                "the host answered `{}` with an unexpected frame",
                self.spec.name
            )),
            Err(error) => Err(describe(error, &self.spec.name)),
        }
    }
}

/// Turn a channel failure into the text the model sees.
///
/// The wording matters: a model that reads "timed out" retries with a smaller
/// request, while "closed" tells it the platform is gone and retrying is
/// pointless.
fn describe(error: ChannelError, tool: &str) -> String {
    match error {
        ChannelError::Closed => {
            format!("{tool}: the host closed the bridge before the tool could run")
        }
        ChannelError::Timeout => format!("{tool}: the host did not answer in time"),
        ChannelError::Protocol(detail) => format!("{tool}: {detail}"),
    }
}

/// Build the registry entries for a session's host tools.
///
/// A duplicate name is refused here rather than silently overwriting: two tools
/// with one name would make the model's call ambiguous and the registry's
/// last-writer-wins behaviour invisible.
pub fn register_host_tools(
    specs: &[HostToolSpec],
    channel: Arc<Channel>,
    timeout: Duration,
    tools: &crate::tool::ToolRegistry,
) -> Result<Vec<String>, String> {
    let mut names = Vec::with_capacity(specs.len());
    for spec in specs {
        if spec.name.trim().is_empty() {
            return Err("a host tool needs a name".into());
        }
        if names.contains(&spec.name) {
            return Err(format!("duplicate host tool name `{}`", spec.name));
        }
        tools.register(HostTool::new(spec.clone(), Arc::clone(&channel), timeout));
        names.push(spec.name.clone());
    }
    Ok(names)
}

/// Names of the tools this crate registers itself, so a host can be told when it
/// tried to shadow one.
pub fn builtin_workspace_tool_names() -> &'static [&'static str] {
    &[
        "read_file",
        "write_file",
        "apply_patch",
        "run_command",
        "workspace_map",
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::{ToolContext, ToolRegistry};
    use serde_json::json;
    use std::io::Cursor;

    fn closed_channel() -> Arc<Channel> {
        let channel = Channel::start_with_timeout(
            Cursor::new(Vec::new()),
            std::io::sink(),
            Duration::from_millis(20),
        );
        for _ in 0..200 {
            if channel.is_closed() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        channel
    }

    fn spec(name: &str) -> HostToolSpec {
        HostToolSpec {
            name: name.into(),
            description: "a host tool".into(),
            parameters: json!({"type": "object", "properties": {}}),
            requires_approval: false,
            read_only: true,
        }
    }

    #[test]
    fn the_schema_is_the_one_the_host_declared() {
        let tool = HostTool::new(spec("ask_user"), closed_channel(), DEFAULT_TOOL_TIMEOUT);
        let schema = tool.schema();
        assert_eq!(schema.name, "ask_user");
        assert_eq!(schema.description, "a host tool");
        assert_eq!(schema.parameters["type"], "object");
    }

    #[test]
    fn approval_comes_from_the_host_declaration() {
        let mut declared = spec("phone_use");
        declared.requires_approval = true;
        let tool = HostTool::new(declared, closed_channel(), DEFAULT_TOOL_TIMEOUT);
        assert!(tool.requires_approval());
    }

    #[test]
    fn a_closed_bridge_becomes_a_tool_error_the_model_can_read() {
        let tool = HostTool::new(spec("ask_user"), closed_channel(), DEFAULT_TOOL_TIMEOUT);
        let call = ToolCall {
            id: "c1".into(),
            kind: "function".into(),
            function: crate::model::FunctionCall {
                name: "ask_user".into(),
                arguments: "{}".into(),
            },
        };
        let context = test_context();
        let error = tool.execute(&context, &call).unwrap_err();
        assert!(error.contains("ask_user"), "{error}");
        assert!(error.contains("closed the bridge"), "{error}");
    }

    #[test]
    fn a_cancelled_call_does_not_reach_the_host() {
        let tool = HostTool::new(spec("ask_user"), closed_channel(), DEFAULT_TOOL_TIMEOUT);
        let call = ToolCall {
            id: "c1".into(),
            kind: "function".into(),
            function: crate::model::FunctionCall {
                name: "ask_user".into(),
                arguments: "{}".into(),
            },
        };
        let context = test_context();
        context.cancellation.cancel();
        let result = tool.execute(&context, &call).unwrap();
        assert!(result.error);
        assert!(result.content.contains("cancelled"));
    }

    #[test]
    fn malformed_arguments_are_reported_before_any_frame_is_sent() {
        let tool = HostTool::new(spec("ask_user"), closed_channel(), DEFAULT_TOOL_TIMEOUT);
        let call = ToolCall {
            id: "c1".into(),
            kind: "function".into(),
            function: crate::model::FunctionCall {
                name: "ask_user".into(),
                arguments: "{not json".into(),
            },
        };
        let error = tool.execute(&test_context(), &call).unwrap_err();
        assert!(error.contains("invalid JSON arguments"), "{error}");
    }

    #[test]
    fn duplicate_names_are_refused_instead_of_overwriting() {
        let registry = ToolRegistry::new();
        let error = register_host_tools(
            &[spec("echo"), spec("echo")],
            closed_channel(),
            DEFAULT_TOOL_TIMEOUT,
            &registry,
        )
        .unwrap_err();
        assert!(error.contains("duplicate host tool name"), "{error}");
    }

    #[test]
    fn an_empty_name_is_refused() {
        let registry = ToolRegistry::new();
        let error = register_host_tools(
            &[spec("  ")],
            closed_channel(),
            DEFAULT_TOOL_TIMEOUT,
            &registry,
        )
        .unwrap_err();
        assert!(error.contains("needs a name"), "{error}");
    }

    #[test]
    fn registered_tools_appear_in_the_registry() {
        let registry = ToolRegistry::new();
        let names = register_host_tools(
            &[spec("ask_user"), spec("chart_display")],
            closed_channel(),
            DEFAULT_TOOL_TIMEOUT,
            &registry,
        )
        .unwrap();
        assert_eq!(names, vec!["ask_user", "chart_display"]);
        let mut registered = registry.names();
        registered.sort();
        assert_eq!(registered, vec!["ask_user", "chart_display"]);
    }

    #[test]
    fn a_selector_travels_beside_the_arguments_and_never_inside_them() {
        let tool = HostTool::new(spec("read_file"), closed_channel(), DEFAULT_TOOL_TIMEOUT);
        let call = ToolCall {
            id: "c1".into(),
            kind: "function".into(),
            function: crate::model::FunctionCall {
                name: "read_file".into(),
                arguments: json!({
                    "path": "notes.md",
                    "result_selector": {"mode":"line_range","start_line":2,"end_line":2}
                })
                .to_string(),
            },
        };
        let arguments = call.parsed_arguments().unwrap();
        let request =
            tool.build_request(&test_context(), &call, arguments, "tool-read_file-1".into());

        assert_eq!(request.arguments, json!({"path": "notes.md"}));
        assert_eq!(
            request.result_selector,
            Some(json!({"mode":"line_range","start_line":2,"end_line":2}))
        );
        let wire = serde_json::to_value(&request).unwrap();
        assert!(
            wire["arguments"].get("result_selector").is_none(),
            "the host tool must not receive a framework field as an argument"
        );
        assert_eq!(wire["result_selector"]["mode"], "line_range");
    }

    fn test_context() -> ToolContext {
        let config = crate::config::AgentConfig::default();
        let runtime = crate::agent_loop::AgentRuntime::new(
            config.clone(),
            Arc::new(crate::host_bridge::model::HostModelClient::new(
                closed_channel(),
                "route",
            )),
            ToolRegistry::new(),
        );
        ToolContext {
            session_id: "s".into(),
            agent_id: "a".into(),
            depth: 0,
            foreground: true,
            config,
            tasks: runtime.tasks().clone(),
            inbox: runtime.inbox().clone(),
            runtime,
            cancellation: crate::tool::CancellationToken::default(),
        }
    }
}

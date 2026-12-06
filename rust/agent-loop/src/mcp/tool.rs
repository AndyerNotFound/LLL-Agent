use super::config::McpToolPolicy;
use super::runtime::Session;
use crate::model::ToolCall;
use crate::tool::{
    CancellationToken, Tool, ToolContext, ToolExecutionMode, ToolResult, ToolSchema,
};
use rmcp::model::{CallToolRequestParams, CallToolResult};
use std::sync::Arc;
use std::time::Duration;

/// An ordinary tool adapter. Policy is fixed by the host's module configuration;
/// fields in the remote tool's arguments can never change transport or scheduling.
pub(super) struct McpTool {
    pub(super) schema: ToolSchema,
    pub(super) remote_name: String,
    pub(super) session: Arc<Session>,
    pub(super) shutdown: CancellationToken,
    pub(super) policy: McpToolPolicy,
    pub(super) request_timeout_millis: u64,
    pub(super) max_result_bytes: usize,
}

impl McpTool {
    fn invoke(
        &self,
        call: &ToolCall,
        cancellation: &CancellationToken,
    ) -> Result<(String, bool), String> {
        let arguments = call
            .parsed_arguments()?
            .as_object()
            .cloned()
            .ok_or("MCP tool arguments must be a JSON object")?;
        let peer = self.session.peer();
        let params = CallToolRequestParams::new(self.remote_name.clone()).with_arguments(arguments);
        let cancellation = CancellationToken::linked(cancellation, &self.shutdown)
            .with_timeout(Duration::from_millis(self.request_timeout_millis));
        let result = self.session.executor.run(&cancellation, async move {
            // Peer::call_tool performs one request, not MRTR/task polling or replay.
            peer.call_tool(params).await.map_err(|_| "MCP tool request failed; execution outcome may be unknown; do not automatically retry".into())
        })?;
        render_result(result, self.max_result_bytes)
    }
}

impl Tool for McpTool {
    fn schema(&self) -> ToolSchema {
        self.schema.clone()
    }

    fn execution_mode(&self, _call: &ToolCall) -> Result<ToolExecutionMode, String> {
        Ok(self.policy.execution.into())
    }

    fn requires_approval(&self) -> bool {
        self.policy.requires_approval
    }

    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let (content, error) = self.invoke(call, &context.cancellation)?;
        Ok(if error {
            ToolResult::err(call, content)
        } else {
            ToolResult::ok(call, content)
        })
    }

    fn execute_background(
        &self,
        _context: &ToolContext,
        call: &ToolCall,
        task: crate::TaskHandle,
    ) -> Result<String, String> {
        // Detached work owns its TaskHandle token, not the foreground dispatch's
        // short-lived token. Explicit task cancellation still reaches the SDK call.
        task.note("MCP tool request running");
        let (content, error) = self.invoke(call, &task.cancellation_token())?;
        if error {
            Err(content)
        } else {
            Ok(content)
        }
    }
}

fn render_result(result: CallToolResult, max_bytes: usize) -> Result<(String, bool), String> {
    let error = result.is_error.unwrap_or(false);
    // Preserve structuredContent AND every text/resource/image/audio block.
    // A text-only host must not silently discard structured or non-text results.
    let content = serde_json::to_string(&result).map_err(|_| "could not encode MCP tool result")?;
    if content.len() > max_bytes {
        return Err("MCP tool result exceeds the host response limit; the tool already replied; do not automatically retry".into());
    }
    Ok((content, error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn result_mapping_preserves_all_content_and_structured_errors() {
        let result: CallToolResult = serde_json::from_value(json!({"content":[{"type":"text","text":"failed"},{"type":"resource_link","uri":"test://item","name":"item"}],"structuredContent":{"reason":"denied"},"isError":true})).unwrap();
        let (text, error) = render_result(result, 4096).unwrap();
        assert!(error);
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["structuredContent"]["reason"], "denied");
        assert_eq!(value["content"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn output_limit_rejects_an_oversized_result_without_leaking_its_body() {
        let result: CallToolResult =
            serde_json::from_value(json!({"content":[{"type":"text","text":"private body"}]}))
                .unwrap();
        let error = render_result(result, 2).unwrap_err();
        assert!(!error.contains("private"));
    }
}

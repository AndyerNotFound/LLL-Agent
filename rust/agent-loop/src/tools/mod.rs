//! Model-facing tools.
//!
//! Two protocols live here and they are deliberately not aliased to each other:
//!
//! * the sub-agent protocol — `dispatch_sub_agent`, `query_sub_agent`,
//!   `control_sub_agent`, `wait_task` — addresses **stable agent uids**, survives
//!   cancellation and follow-up messages, and keeps the per-round execution handle
//!   (`task_uid`) internal;
//! * the generic task protocol — `demo_background`, `query_task` — addresses **task
//!   uids** and knows nothing about agent identity. `demo_background` exists only in the
//!   demo binary; MCP is the only product path that dispatches generic background work.

mod background;
mod basic;
mod control_subagent;
mod query_subagent;
mod query_task;
mod subagent;
mod task_list;
mod wait_task;
mod workspace;

pub use background::BackgroundTaskTool;
pub use basic::{CalculatorTool, EchoTool};
pub use control_subagent::ControlSubAgentTool;
pub use query_subagent::QuerySubAgentTool;
pub use query_task::QueryTaskTool;
pub use subagent::DispatchSubAgentTool;
pub use task_list::UpdateTaskListTool;
pub use wait_task::WaitTaskTool;
pub use workspace::{
    ApplyPatchTool, ReadFileTool, RunCommandTool, WorkspaceMapTool, WriteFileTool,
};

/// The name hosts register this tool under (`SubAgentTool`), kept as a second export of
/// [`DispatchSubAgentTool`] so existing registrations keep compiling. It is the new
/// implementation, not the old `prompt`/`foreground` interface.
pub use subagent::DispatchSubAgentTool as SubAgentTool;

/// Register the five workspace tools on an existing registry.
///
/// [`crate::agent::GenericAgentBuilder::build`] calls this when a workspace is
/// configured, so a host only needs it when it assembles a registry by hand.
pub fn register_workspace(
    workspace: std::sync::Arc<crate::workspace::Workspace>,
    tools: &crate::tool::ToolRegistry,
) {
    workspace::register(workspace, tools);
}

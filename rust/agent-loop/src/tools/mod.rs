//! Model-facing tools.
//!
//! Two identities travel through the surface and are never aliased to each other:
//!
//! * a **stable agent uid** — a sub-agent conversation that survives cancellation,
//!   follow-up messages and reroll lineage (`dispatch_sub_agent`,
//!   `control_sub_agent`);
//! * a **task uid** — one execution record: a background task, or a single round of a
//!   sub-agent. `demo_background` is the only demo producer and MCP is the only product
//!   one.
//!
//! `inspect` is the single read side for both: `uid` returns the conversation snapshot,
//! `task_uid` returns the execution record, and an omitted selector lists the caller's
//! direct children plus its background tasks.

mod background;
mod basic;
mod control_subagent;
mod inspect;
mod subagent;
mod task_list;
mod workspace;

pub use background::BackgroundTaskTool;
pub use basic::{CalculatorTool, EchoTool};
pub use control_subagent::ControlSubAgentTool;
pub use inspect::InspectTool;
pub use subagent::DispatchSubAgentTool;
pub use task_list::UpdateTaskListTool;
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

//! Model-facing tools.
//!
//! Two protocols live here and they are deliberately not aliased to each other:
//!
//! * the sub-agent protocol — `dispatch_sub_agent`, `query_sub_agent`,
//!   `control_sub_agent`, `wait_task` — addresses **stable agent uids**, survives
//!   cancellation and follow-up messages, and keeps the per-round execution handle
//!   (`task_uid`) internal;
//! * the generic task protocol — `run_in_background`, `query_task` — addresses **task
//!   uids** and knows nothing about agent identity.

mod background;
mod basic;
mod control_subagent;
mod query_subagent;
mod query_task;
mod subagent;
mod task_list;
mod wait_task;

pub use background::BackgroundTaskTool;
pub use basic::{CalculatorTool, EchoTool, SleepTool};
pub use control_subagent::ControlSubAgentTool;
pub use query_subagent::QuerySubAgentTool;
pub use query_task::QueryTaskTool;
pub use subagent::DispatchSubAgentTool;
pub use task_list::UpdateTaskListTool;
pub use wait_task::WaitTaskTool;

/// The name hosts register this tool under (`SubAgentTool`), kept as a second export of
/// [`DispatchSubAgentTool`] so existing registrations keep compiling. It is the new
/// implementation, not the old `prompt`/`foreground` interface.
pub use subagent::DispatchSubAgentTool as SubAgentTool;

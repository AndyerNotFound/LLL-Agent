//! Rust Agent Loop core. Model clients and tools are traits so hosts can supply platform adapters.
//!
//! [`agent::GenericAgent`] wires the five stages a host normally configures
//! separately: user input -> [`providers`] routing -> [`network`] transport ->
//! [`harness`] classification -> [`outbox`] admission -> [`tool_loop`] execution -> [`inbox`] takes.
//! The stages remain usable on their own; the generic agent only owns the
//! composition.
//!
//! Routing model:
//!
//! * `Foreground` tools run inside the current step and their output is returned directly
//!   as that step's tool result. Nothing is queued in the inbox.
//! * `BackgroundPoll` tools return a task UID immediately and keep one replaceable
//!   snapshot that the parent pulls with `inspect`.
//! * `BackgroundLinear` tools return a task UID immediately and push every in-flight
//!   state change to the parent's status feed.
//!
//! Both background shapes deliver their terminal result as one ordinary inbox message,
//! so a finished task is indistinguishable from any other queued message.
//!
//! [`feedback`] lets the host schedule external observations or release them through
//! custom rules. The addressed loop receives them through the priority inbox.

pub mod agent;
pub mod agent_loop;
pub mod compaction;
pub mod config;
pub mod context_compactor;
pub mod feedback;
pub mod harness;
pub mod host_bridge;
pub mod inbox;
pub mod mcp;
pub mod model;
pub mod network;
pub mod openai;
pub mod optimization;
pub mod outbox;
pub mod providers;
/// Shared per-call result selector; tool schemas and request projection use it.
mod result_selector;
pub mod subagent;
pub mod task;
pub mod task_key;
pub mod task_list;
pub mod tool;
pub mod tool_detail;
pub mod tool_loop;
pub mod tools;
pub mod workspace;

pub use agent::{GenericAgent, GenericAgentBuilder, PIPELINE};
pub use agent_loop::{
    AgentLoop, AgentRuntime, RunResult, RunStatus, RunStreamEvent, TaskDispatch, TaskHandle,
    TaskSpec,
};
pub use compaction::{
    CompactionConfig, CompactionPlanner, CompactionPolicy, CompactionReport, ModelCompactionRule,
    RetainRule, COMPACTION_SUMMARY_NAME,
};
pub use config::AgentConfig;
pub use feedback::{
    Feedback, FeedbackAction, FeedbackDelivery, FeedbackError, FeedbackEvent, FeedbackId,
    FeedbackSignal, FeedbackSpec, VirtualTick,
};
pub use harness::{Harness, HarnessReply};
pub use inbox::{
    Inbox, InboxMessage, Take, TakeKind, TakeOutcome, TaskSnapshot, TaskStatusUpdate, ToolTake,
};
pub use model::{
    CacheHint, Message, ModelClient, ModelCompletion, ModelContext, ModelFailure, ModelFailureKind,
    Reply, Role, ToolCall, Usage,
};
pub use network::{
    ModuleClient, NetworkClient, NetworkConfig, NetworkError, NetworkIoConfig, NetworkRequest,
    NetworkResponse, NetworkStreamResponse, StrictSecurityMode,
};
pub use outbox::{
    Outbox, OutboxAdmission, OutboxError, OutboxLane, OutboxLimits, OutboxPermit, OutboxPolicy,
    OutboxPriority, OutboxQueueEntry, OutboxRequest, OutboxReservation, OutboxSnapshot,
    OutboxStats,
};
pub use providers::{
    KeyConfig, ProviderConfig, ProviderError, ProviderRouter, ProvidersConfig, RouteConfig,
    RouteTarget, SecretSource, SelectionStrategy,
};
pub use task::{TaskKind, TaskMode, TaskRecord, TaskState, TaskStore};
pub use task_key::{idempotency_key, idempotency_key_for_call};
pub use task_list::{
    default_state_dir, CompletionMode, CompletionSpec, ConditionStatus, Criterion, TaskAction,
    TaskCounts, TaskDraft, TaskListClock, TaskListError, TaskListNoteKind, TaskListNotice,
    TaskListStore, TaskListView, TaskReminder, TaskRequest, TaskStatus, TaskView, ToolCondition,
    ToolObservation,
};
pub use tool::{
    ApprovalHandler, CancellationToken, Tool, ToolContext, ToolExecutionMode, ToolRegistry,
    ToolResult, ToolSchema,
};
pub use tool_detail::ToolDetail;
pub use workspace::{
    CommandAccess, CommandOutcome, CommandRequest, CommandRule, MaskStyle, NetworkAccess,
    NetworkIsolation, PathGuard, SandboxMode, Workspace, WorkspaceConfig, WorkspaceError,
    WorkspaceErrorKind,
};

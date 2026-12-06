//! Agent inbox for user input and tool replies. Each receiving agent owns one
//! [`AgentInbox`]. Producers use an [`InboxSender`] or [`ToolReplySender`].
//! A [`HistoryStore`] commit acknowledges delivery. Unread payloads that exceed
//! the memory budget use temporary files scoped to this inbox instance. Only a
//! history commit persists an event across inbox restarts.
//!
//! If a delivery fails, the loop drives retries by receiving and committing
//! the same selection. After three retries, [`InboxError::DeliveryPaused`]
//! prompts the loop to report [`AgentInbox::failed_delivery`] and wait for
//! [`AgentInbox::retry_failed_delivery`]. The selection and its reservations
//! stay with the inbox during the pause, including its original message IDs.
//!
//! The agent loop calls [`AgentInbox::begin_generation`] before requesting a
//! model response. It reserves the response's tool batch using
//! [`AgentInbox::begin_tool_batch`] before launching any workers. If reservation
//! fails, the caller handles the model response without launching the batch.
//! After generation without tools or after dispatch, [`AgentInbox::finish_step`]
//! opens the next receive point. The loop commits each eligible selection to
//! history before using it. A selection containing provider replies belongs
//! immediately after its originating provider tool calls in the model context.
//! A model error after a history commit can be handled by finishing the step
//! and retrying generation from the committed history. In-flight detached
//! tools can still complete through their original reply senders.
//! Provider reply batches take precedence over user inputs and background
//! results. Outside of a provider batch, user input is FIFO and background
//! results gain priority after [`InboxConfig::promote_background_after`].
//! The model adapter must render background results as tool-originated data.
//!
//! # Tool safety and approval routing
//!
//! Register trusted handlers in a [`ToolRegistry`] and use
//! [`ToolDispatcher::prepare_batch`] to reserve their replies before running jobs.
//! Unknown tools produce [`ToolRejection::UnknownTool`] in the calling inbox;
//! known tools without an approval requirement run directly inside their job.
//! Required approvals go to the direct parent's [`AgentInbox::approval_receiver`],
//! or to the session's [`ApprovalInbox`] for a root agent. An unavailable parent
//! falls back to the user; an explicit denial is final. Create descendants through
//! [`AgentInbox::child_factory`] to preserve this rule at every generation.
//!
//! Approval prompts are a separate, bounded control channel, not model-authored
//! chat messages or history payloads. The loop/UI must service that channel even
//! while waiting on provider replies. Ordinary inbox input cannot authorize a job.
//! A prepared job may await approval after [`AgentInbox::finish_step`]. Dropping
//! a job without running it rejects the call; closing/expiring an inbox prevents
//! admission of a handler, but does not forcibly interrupt an admitted handler.
//! Only the history transaction persists results across inbox restarts. Approval
//! decisions are not reusable grants and pending prompts do not survive a restart.

#![forbid(unsafe_code)]

mod approval;
mod dispatcher;
mod history;
mod inbox;
mod lineage;
mod model;
mod pending;
mod queue;
mod staging;
mod tool;

pub use approval::{
    ApprovalDecision, ApprovalInbox, ApprovalPrompt, ApprovalReceiver, ApprovalRoute,
};
pub use dispatcher::{ApprovalTimeouts, ToolDispatcher, ToolJob};
pub use history::{HistoryEntry, HistoryStore, SqliteHistory, SqliteHistoryError};
pub use inbox::{AgentInbox, Delivery, InboxSender, InboxShutdown, ToolReplySender};
pub use lineage::ChildInboxFactory;
pub use model::{
    AgentAddress, AgentPhase, DeliveryFailure, DeliveryFailureStage, HistoryMessage, InboxConfig,
    InboxError, MessageKind, ReplyStatus, ToolCallId, ToolMode, ToolOutcome, ToolRejection,
    ToolRequest,
};
pub use tool::{ApprovalPolicy, ToolCall, ToolInvocation, ToolRegistry, ToolRegistryError};

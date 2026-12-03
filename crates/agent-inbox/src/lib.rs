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

#![forbid(unsafe_code)]

mod history;
mod inbox;
mod model;
mod pending;
mod queue;
mod staging;

pub use history::{HistoryEntry, HistoryStore, SqliteHistory, SqliteHistoryError};
pub use inbox::{AgentInbox, Delivery, InboxSender, InboxShutdown, ToolReplySender};
pub use model::{
    AgentAddress, AgentPhase, DeliveryFailure, DeliveryFailureStage, HistoryMessage, InboxConfig,
    InboxError, MessageKind, ReplyStatus, ToolCallId, ToolMode, ToolOutcome, ToolRequest,
};

use std::{fmt, sync::Arc, time::Duration};

use thiserror::Error;
use uuid::Uuid;

const MAX_IDENTIFIER_BYTES: usize = 256;
pub(crate) const MAX_MESSAGES: usize = 1024;
pub(crate) const MAX_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentAddress {
    session_id: Box<str>,
    agent_id: Box<str>,
}

impl AgentAddress {
    pub fn new(session_id: &str, agent_id: &str) -> Result<Self, InboxError> {
        validate_identifier(session_id)?;
        validate_identifier(agent_id)?;
        Ok(Self {
            session_id: session_id.into(),
            agent_id: agent_id.into(),
        })
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn agent_id(&self) -> &str {
        &self.agent_id
    }
}

pub(crate) fn validate_identifier(value: &str) -> Result<(), InboxError> {
    if value.is_empty() || value.len() > MAX_IDENTIFIER_BYTES {
        return Err(InboxError::InvalidIdentifier);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
pub struct InboxConfig {
    /// Includes reservations and messages waiting for a history commit. Valid range: 1–1024.
    pub max_messages: usize,
    /// Total UTF-8 payload budget across memory and spill files, including tool reservations.
    /// Defaults to 16 MiB. Valid range: 1 byte–16 MiB.
    pub max_payload_bytes: usize,
    /// Resident unread payload bytes. Defaults to 8 MiB. Zero spills all nonempty payloads.
    /// Valid range: 0–16 MiB. Receiving can load a spilled selection up to the total budget.
    pub max_in_memory_bytes: usize,
    /// UTF-8 bytes per tool result, including the truncation marker. Defaults to 16 KiB.
    /// Valid range: 1 byte–16 MiB.
    pub max_tool_output_bytes: usize,
    pub promote_background_after: Duration,
    /// Base retry delay (200 ms by default). An unread delivery gets three retries
    /// at one, two, and four times this delay before pausing for manual recovery.
    pub history_retry_delay: Duration,
}

impl Default for InboxConfig {
    fn default() -> Self {
        Self {
            max_messages: 256,
            max_payload_bytes: MAX_PAYLOAD_BYTES,
            max_in_memory_bytes: 8 * 1024 * 1024,
            max_tool_output_bytes: 16 * 1024,
            promote_background_after: Duration::from_secs(2),
            history_retry_delay: Duration::from_millis(200),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentPhase {
    Idle,
    Generating,
    Dispatching,
    Closed,
}

/// The last failed attempt of a delivery paused for manual recovery.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeliveryFailureStage {
    /// The receiver could not load a staged payload.
    SpillRead,
    /// The history store did not acknowledge the commit.
    HistoryCommit,
    /// The receiver dropped the delivery without committing to history.
    Uncommitted,
}

/// Metadata for an unread selection whose retry budget is exhausted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeliveryFailure {
    pub stage: DeliveryFailureStage,
    /// Original IDs in delivery order, including all replies in a provider batch.
    pub message_ids: Box<[Uuid]>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolCallId {
    pub uid: Uuid,
    pub provider_id: Arc<str>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolMode {
    Blocking {
        reply_bytes: usize,
    },
    /// Reserves a separate slot for the dispatch receipt and the terminal result.
    Detached {
        completion_bytes: usize,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct ToolRequest<'a> {
    pub provider_call_id: &'a str,
    pub mode: ToolMode,
    /// Starts when the batch is registered. Expiry produces a terminal timeout.
    /// A result submitted before expiry can finish staging. A failed write can be retried before expiry.
    pub timeout: Duration,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolOutcome {
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplyStatus {
    Dispatched,
    DispatchFailed,
    Rejected(ToolRejection),
    Completed(ToolOutcome),
}

/// Why a call ended before the tool was launched. The model adapter can render
/// this reason with the original provider call ID, without echoing arguments.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum ToolRejection {
    #[error("the requested tool does not exist")]
    UnknownTool,
    #[error("approval was denied and the tool did not run")]
    ApprovalDenied,
    #[error("approval could not be obtained and the tool did not run")]
    ApprovalUnavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MessageKind {
    UserInput,
    ToolReply {
        call: ToolCallId,
        status: ReplyStatus,
    },
    BackgroundResult {
        call: ToolCallId,
        outcome: ToolOutcome,
    },
}

/// A delivery event whose ID is reused if the history commit needs retrying.
#[derive(Clone, Eq, PartialEq)]
pub struct HistoryMessage {
    pub id: Uuid,
    pub kind: MessageKind,
    pub payload: Box<str>,
}

impl HistoryMessage {
    pub(crate) fn new(kind: MessageKind, payload: &str) -> Self {
        Self {
            id: Uuid::new_v4(),
            kind,
            payload: payload.into(),
        }
    }
}

impl fmt::Debug for HistoryMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HistoryMessage")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("payload_bytes", &self.payload.len())
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum InboxError {
    #[error("inbox limit is out of range or history retry delay is zero")]
    InvalidConfig,
    #[error("identifiers must contain between 1 and 256 UTF-8 bytes")]
    InvalidIdentifier,
    #[error("a child must have a different agent ID than its parent")]
    SameAgentId,
    #[error("tool batch must contain at least one request")]
    EmptyBatch,
    #[error("provider call IDs must be unique within a batch")]
    DuplicateProviderCallId,
    #[error("tool timeout must be positive and fit on the monotonic clock")]
    InvalidTimeout,
    #[error("agent is in the wrong phase for this operation")]
    WrongPhase,
    #[error("a tool batch or history commit is pending")]
    PendingDelivery,
    #[error("inbox delivery is paused after exhausting its retries")]
    DeliveryPaused,
    #[error("inbox has no capacity for this input")]
    Full,
    #[error("tool payload exceeds its reserved byte limit")]
    PayloadTooLarge,
    #[error("inbox spill write failed ({0:?})")]
    SpillWrite(std::io::ErrorKind),
    #[error("inbox spill read failed ({0:?})")]
    SpillRead(std::io::ErrorKind),
    #[error("the inbox was closed")]
    Closed,
    #[error("the call has expired, been rejected, or already left the inbox")]
    InactiveCall,
    #[error("this call already received an event of this kind")]
    DuplicateReply,
    #[error("dispatch receipts are only used for detached calls")]
    UnexpectedDispatchReceipt,
}

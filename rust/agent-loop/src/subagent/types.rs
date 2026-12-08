//! Stable, serializable sub-agent protocol. Agent UIDs identify conversations;
//! task UIDs identify one execution of a conversation.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DispatchRequest {
    pub task: String,
    pub name: Option<String>,
    pub background: bool,
    pub model: Option<String>,
    pub allowed_tools: Option<Vec<String>>,
    /// `parent`, `user`, or a UID on the child's ancestor chain.
    pub approver: Option<String>,
}

impl Default for DispatchRequest {
    fn default() -> Self {
        Self {
            task: String::new(),
            name: None,
            background: true,
            model: None,
            allowed_tools: None,
            approver: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubAgentStatus {
    Failure,
    #[default]
    #[serde(rename = "In pending")]
    InPending,
    Completed,
    Canceled,
}

impl SubAgentStatus {
    /// Wire label. The `In pending` spelling is part of the published vocabulary: it covers
    /// an admitted round, a running round, and a round waiting for tool approval, so an
    /// in-progress conversation never has a returnable result of its own.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Failure => "Failure",
            Self::InPending => "In pending",
            Self::Completed => "Completed",
            Self::Canceled => "Canceled",
        }
    }

    pub fn is_terminal(self) -> bool {
        self != Self::InPending
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlAction {
    Cancel,
    SendMessage,
    Approval,
    Reroll,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageDelivery {
    #[default]
    Inbox,
    Interrupt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approve,
    Deny,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlRequest {
    #[serde(default)]
    pub uid: Option<String>,
    pub action: ControlAction,
    /// Bridge hosts persist the new identity before allowing the reroll to run.
    #[serde(default)]
    pub defer_start: bool,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub delivery: MessageDelivery,
    #[serde(default)]
    pub approval_id: Option<String>,
    #[serde(default)]
    pub decision: Option<ApprovalDecision>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "uid", rename_all = "snake_case")]
pub enum Approver {
    Agent(String),
    User,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Denied,
    Canceled,
    Expired,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub uid: String,
    pub task_uid: Option<String>,
    pub session_id: String,
    pub approver: Approver,
    pub tool_name: String,
    pub arguments: Value,
    pub status: ApprovalStatus,
    pub reason: Option<String>,
    pub created_at_millis: u128,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubAgentSnapshot {
    pub uid: String,
    pub session_id: String,
    pub parent_uid: String,
    pub name: String,
    pub task: String,
    pub model: String,
    pub allowed_tools: Vec<String>,
    pub approver: Option<Approver>,
    pub status: SubAgentStatus,
    pub task_uid: Option<String>,
    pub task_uids: Vec<String>,
    pub round: u64,
    pub output: String,
    pub error: Option<String>,
    pub approvals: Vec<ApprovalRequest>,
    pub reroll_of: Option<String>,
    pub created_at_millis: u128,
    pub updated_at_millis: u128,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ControlResult {
    pub uid: String,
    pub status: SubAgentStatus,
    pub task_uid: Option<String>,
    pub new_uid: Option<String>,
    pub skipped: bool,
    pub error: Option<String>,
}

/// One execution round of a sub-agent conversation, addressed by its own task uid.
///
/// Every round keeps an immutable record: resuming a completed conversation creates a new
/// task uid and never rewrites the previous one. That is what makes a superseded inbox
/// result still readable after a later round replaces it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubAgentRound {
    pub uid: String,
    pub task_uid: String,
    /// One-based position of this round inside the conversation, when it can be mapped.
    pub round: Option<u64>,
    pub state: crate::TaskState,
    pub result: String,
    pub error: Option<String>,
    pub updated_at_millis: u128,
}

/// Trusted platform preset. Only IPC hosts may supply this; the model dispatch
/// schema deliberately has no prompt, history, or arbitrary route fields.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HostPreset {
    pub system_prompt: String,
    pub messages: Vec<crate::Message>,
    pub model: Option<String>,
}

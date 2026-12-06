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

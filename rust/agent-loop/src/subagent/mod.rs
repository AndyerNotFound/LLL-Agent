//! Stateful sub-agent conversations with stable identities and per-run task records.
//!
//! The supervisor is owned by one AgentRuntime. Nothing here survives a process
//! restart. Background answers use the ordinary task inbox; messages use the
//! existing addressed feedback/interrupt lane. Tool side effects are never undone
//! or replayed by interruption or reroll.

mod approval;
mod control;
mod lifecycle;
mod manager;
mod runtime;
mod types;

pub(crate) use manager::Supervisor;
pub use types::{
    ApprovalDecision, ApprovalRequest, ApprovalStatus, Approver, ControlAction, ControlRequest,
    ControlResult, DispatchRequest, HostPreset, MessageDelivery, SubAgentRound, SubAgentSnapshot,
    SubAgentStatus,
};

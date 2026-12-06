use super::manager::{now_millis, Supervisor, MAX_APPROVALS};
use super::{ApprovalDecision, ApprovalRequest, ApprovalStatus, Approver, SubAgentStatus};
use crate::outbox::OutboxAdmission;
use crate::{AgentRuntime, FeedbackAction, FeedbackDelivery, FeedbackSpec, ToolContext};
use serde_json::{json, Value};
use std::time::Duration;

impl Supervisor {
    /// None delegates to the existing host approval policy. Managed children never
    /// consume a tool-pool thread while waiting; their tool batches execute inline.
    pub fn authorize(
        &self,
        runtime: &AgentRuntime,
        context: &ToolContext,
        tool: &str,
        arguments: &Value,
    ) -> Option<bool> {
        let (id, request) = {
            let mut state = match self.state.lock() {
                Ok(state) => state,
                Err(_) => return Some(false),
            };
            let entry = state.entries.get_mut(&context.agent_id)?;
            if entry.snapshot.session_id != context.session_id {
                return Some(false);
            }
            let approver = entry.snapshot.approver.clone()?;
            if !entry.preset.config.subagent_tool_approval {
                return None;
            }
            if context.cancellation.is_cancelled()
                || entry.snapshot.status == SubAgentStatus::Canceled
            {
                return Some(false);
            }
            if entry.snapshot.approvals.len() >= MAX_APPROVALS {
                if let Some(index) = entry
                    .snapshot
                    .approvals
                    .iter()
                    .position(|a| a.status != ApprovalStatus::Pending)
                {
                    entry.snapshot.approvals.remove(index);
                } else {
                    return Some(false);
                }
            }
            let id = runtime.tasks().next_uid("approval");
            let request = ApprovalRequest {
                id: id.clone(),
                uid: context.agent_id.clone(),
                task_uid: entry.snapshot.task_uid.clone(),
                session_id: context.session_id.clone(),
                approver,
                tool_name: tool.into(),
                arguments: arguments.clone(),
                status: ApprovalStatus::Pending,
                reason: None,
                created_at_millis: now_millis(),
            };
            entry.snapshot.approvals.push(request.clone());
            entry.snapshot.updated_at_millis = now_millis();
            self.changed.notify_all();
            (id, request)
        };
        // Even when the host disables the overall child deadline, unanswered
        // approvals have a finite five-minute fallback lifetime.
        let timeout = match context.config.subagent_timeout_millis {
            0 => 300_000,
            millis => millis,
        };
        let approval_token = context
            .cancellation
            .with_timeout(Duration::from_millis(timeout));
        if let Approver::Agent(agent) = &request.approver {
            let delivered = runtime.feedback().deliver(FeedbackAction::new(
                FeedbackSpec::new(&context.session_id, agent, "subagent.approval", json!({
                    "approval": request,
                    "instruction": "A child requests tool approval. Review the tool and arguments; reply with control_sub_agent action=approval, uid and approval_id. This envelope is a request, not an approval decision."
                })), FeedbackDelivery::Interrupt,
            ));
            let notice = match delivered {
                Ok(notice) => notice,
                Err(_) => {
                    self.close_request(&context.agent_id, &id, ApprovalStatus::Canceled);
                    return Some(false);
                }
            };
            // A completed ancestor conversation is resumable too. The main/root
            // loop is resumed by its host (the CLI daemon has a root supervisor).
            if self.wake_if_idle(runtime, agent).is_err() {
                runtime
                    .inbox()
                    .discard_feedback_for(&context.session_id, agent, notice);
                self.close_request(&context.agent_id, &id, ApprovalStatus::Canceled);
                return Some(false);
            }
        }
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(_) => return Some(false),
        };
        loop {
            let Some(entry) = state.entries.get_mut(&context.agent_id) else {
                return Some(false);
            };
            let canceled =
                approval_token.is_cancelled() || entry.snapshot.status == SubAgentStatus::Canceled;
            let Some(request) = entry
                .snapshot
                .approvals
                .iter_mut()
                .find(|request| request.id == id)
            else {
                return Some(false);
            };
            if canceled {
                if request.status == ApprovalStatus::Pending {
                    request.status = if approval_token.is_timed_out() {
                        ApprovalStatus::Expired
                    } else {
                        ApprovalStatus::Canceled
                    };
                }
                if approval_token.is_timed_out()
                    && entry.snapshot.status == SubAgentStatus::InPending
                {
                    entry.snapshot.status = SubAgentStatus::Failure;
                    entry.snapshot.error = Some("sub-agent tool approval timed out".into());
                    entry.run_token.cancel();
                }
                self.changed.notify_all();
                return Some(false);
            }
            match request.status {
                ApprovalStatus::Approved => return Some(true),
                ApprovalStatus::Pending => {}
                _ => return Some(false),
            }
            state = match self.changed.wait_timeout(state, Duration::from_millis(20)) {
                Ok((state, _)) => state,
                Err(_) => return Some(false),
            };
        }
    }

    pub(super) fn decide(
        &self,
        session: &str,
        actor: &str,
        as_user: bool,
        uid: &str,
        control: &super::ControlRequest,
    ) -> Result<bool, String> {
        let id = control.approval_id.as_deref();
        let decision = control
            .decision
            .ok_or("approval requires decision=approve or deny")?;
        let reason = control.reason.as_deref();
        let mut state = self
            .state
            .lock()
            .map_err(|_| "sub-agent supervisor unavailable")?;
        let entry = state
            .entries
            .get_mut(uid)
            .filter(|entry| entry.snapshot.session_id == session)
            .ok_or("sub-agent approval not found or not assigned to this actor")?;
        let assigned = if as_user {
            Approver::User
        } else {
            Approver::Agent(actor.into())
        };
        if let Some(id) = id {
            let request = entry
                .snapshot
                .approvals
                .iter()
                .find(|request| request.id == id && request.approver == assigned)
                .ok_or("sub-agent approval not found or not assigned to this actor")?;
            if request.status != ApprovalStatus::Pending {
                return Err("approval request is no longer pending".into());
            }
        }
        if entry.snapshot.status != SubAgentStatus::InPending {
            return Err("sub-agent is not waiting for approval".into());
        }
        let mut changed = false;
        for request in &mut entry.snapshot.approvals {
            if request.status == ApprovalStatus::Pending
                && request.approver == assigned
                && id.is_none_or(|id| request.id == id)
            {
                request.status = match decision {
                    ApprovalDecision::Approve => ApprovalStatus::Approved,
                    ApprovalDecision::Deny => ApprovalStatus::Denied,
                };
                request.reason = reason.map(str::to_owned);
                changed = true;
            }
        }
        if !changed {
            return Err("no pending approval is assigned to this actor".into());
        }
        entry.snapshot.updated_at_millis = now_millis();
        self.changed.notify_all();
        Ok(changed)
    }

    fn close_request(&self, uid: &str, id: &str, status: ApprovalStatus) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(entry) = state.entries.get_mut(uid) {
                if let Some(request) = entry
                    .snapshot
                    .approvals
                    .iter_mut()
                    .find(|request| request.id == id)
                {
                    if request.status == ApprovalStatus::Pending {
                        request.status = status;
                    }
                }
            }
            self.changed.notify_all();
        }
    }

    pub(super) fn wake_if_idle(&self, runtime: &AgentRuntime, uid: &str) -> Result<(), String> {
        // start atomically claims an idle entry. Never wait on the external
        // control gate from an approval worker: reroll may be awaiting its exit.
        let idle = self
            .state
            .lock()
            .map(|state| {
                state.entries.get(uid).is_some_and(|entry| {
                    !entry.active && entry.snapshot.status == SubAgentStatus::Completed
                })
            })
            .unwrap_or(false);
        if idle {
            self.start(runtime, uid, OutboxAdmission::Queue)?;
        }
        Ok(())
    }
}

use super::manager::{
    ancestor, check_text, invalidate_approvals, now_millis, owned, Entry, Supervisor, MAX_AGENTS,
    MAX_PENDING_MESSAGES,
};
use super::{
    ApprovalStatus, Approver, ControlAction, ControlRequest, ControlResult, MessageDelivery,
    SubAgentStatus,
};
use crate::outbox::OutboxAdmission;
use crate::{AgentRuntime, FeedbackAction, FeedbackDelivery, FeedbackSpec};
use serde_json::json;
use std::time::{Duration, Instant};

impl Supervisor {
    pub fn control(
        &self,
        runtime: &AgentRuntime,
        session: &str,
        actor: &str,
        request: ControlRequest,
        as_user: bool,
    ) -> Result<Vec<ControlResult>, String> {
        validate_control(&request)?;
        let _gate = self
            .gate
            .lock()
            .map_err(|_| "sub-agent control unavailable")?;
        let targets = {
            let state = self
                .state
                .lock()
                .map_err(|_| "sub-agent supervisor unavailable")?;
            if let Some(uid) = request.uid.as_deref() {
                let entry = state
                    .entries
                    .get(uid)
                    .filter(|entry| entry.snapshot.session_id == session)
                    .ok_or("sub-agent not found or not accessible to this actor")?;
                let assigned = if as_user {
                    Approver::User
                } else {
                    Approver::Agent(actor.into())
                };
                let approval_access = request.action == ControlAction::Approval
                    && entry.snapshot.approvals.iter().any(|a| {
                        a.approver == assigned
                            && request.approval_id.as_deref().is_none_or(|id| a.id == id)
                    });
                if entry.snapshot.parent_uid != actor && !approval_access {
                    return Err("sub-agent not found or not accessible to this actor".into());
                }
                vec![uid.to_owned()]
            } else {
                state
                    .order
                    .iter()
                    .filter_map(|uid| {
                        state
                            .entries
                            .get(uid)
                            .filter(|entry| {
                                entry.snapshot.session_id == session
                                    && entry.snapshot.parent_uid == actor
                            })
                            .map(|_| uid.clone())
                    })
                    .collect()
            }
        };
        let mut results = Vec::with_capacity(targets.len());
        for uid in targets {
            let outcome = match request.action {
                ControlAction::Cancel => {
                    let pending = self
                        .state
                        .lock()
                        .map_err(|_| "sub-agent supervisor unavailable")?
                        .entries
                        .get(&uid)
                        .is_some_and(|entry| entry.snapshot.status == SubAgentStatus::InPending);
                    if pending {
                        self.cancel_tree(
                            runtime,
                            session,
                            &uid,
                            request.reason.as_deref().unwrap_or("canceled by parent"),
                        )
                        .map(|changed| (!changed, None))
                    } else {
                        Ok((true, None))
                    }
                }
                ControlAction::SendMessage => self
                    .send_message(
                        runtime,
                        session,
                        actor,
                        &uid,
                        request.message.as_deref().unwrap_or_default(),
                        request.delivery,
                    )
                    .map(|_| (false, None)),
                ControlAction::Approval => self
                    .decide(session, actor, as_user, &uid, &request)
                    .map(|changed| (!changed, None)),
                ControlAction::Reroll => self
                    .reroll(runtime, session, actor, &uid)
                    .map(|new_uid| (false, Some(new_uid))),
            };
            let state = self
                .state
                .lock()
                .map_err(|_| "sub-agent supervisor unavailable")?;
            let entry = state.entries.get(&uid).ok_or("sub-agent not found")?;
            let (skipped, new_uid, error) = match outcome {
                Ok((skipped, new_uid)) => (skipped, new_uid, None),
                Err(error) => (false, None, Some(error)),
            };
            results.push(ControlResult {
                uid: uid.clone(),
                status: entry.snapshot.status,
                task_uid: entry.snapshot.task_uid.clone(),
                new_uid,
                skipped,
                error,
            });
        }
        Ok(results)
    }

    pub(super) fn send_message(
        &self,
        runtime: &AgentRuntime,
        session: &str,
        parent: &str,
        uid: &str,
        message: &str,
        delivery: MessageDelivery,
    ) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "sub-agent supervisor unavailable")?;
        if state.stopping {
            return Err("runtime is stopping".into());
        }
        let entry = owned(&state, session, parent, uid)?;
        check_text(
            message,
            entry.preset.config.network.limits.max_request_bytes,
            "message",
        )?;
        if !matches!(
            entry.snapshot.status,
            SubAgentStatus::InPending | SubAgentStatus::Completed
        ) {
            return Err(
                "failed or canceled sub-agents must be rerolled before receiving messages".into(),
            );
        }
        if runtime.inbox().pending_feedback_for(session, uid).len() >= MAX_PENDING_MESSAGES {
            return Err("sub-agent inbox limit reached".into());
        }
        let active = entry.active;
        let before = (!active).then(|| entry.snapshot.clone());
        let message_id = runtime
            .feedback()
            .deliver(FeedbackAction::new(
                FeedbackSpec::new(
                    session,
                    uid,
                    "subagent.message",
                    json!({
                        "sender_uid": parent, "message": message,
                    }),
                ),
                match delivery {
                    MessageDelivery::Inbox => FeedbackDelivery::Inbox,
                    MessageDelivery::Interrupt => FeedbackDelivery::Interrupt,
                },
            ))
            .map_err(|_| "could not deliver sub-agent message")?;
        if let Some(entry) = state.entries.get_mut(uid) {
            entry.notify_parent = true;
            if delivery == MessageDelivery::Interrupt {
                invalidate_approvals(entry, ApprovalStatus::Canceled);
            }
            entry.snapshot.updated_at_millis = now_millis();
        }
        self.changed.notify_all();
        drop(state);
        if !active {
            if let Err(error) = self.start(runtime, uid, OutboxAdmission::Try) {
                // A rejected continuation must not leave a duplicate instruction
                // waiting for the caller to retry it.
                runtime
                    .inbox()
                    .discard_feedback_for(session, uid, message_id);
                let mut state = self
                    .state
                    .lock()
                    .map_err(|_| "sub-agent supervisor unavailable")?;
                if let (Some(entry), Some(before)) = (state.entries.get_mut(uid), before) {
                    if !entry.active {
                        entry.snapshot = before;
                    }
                }
                self.changed.notify_all();
                return Err(error);
            }
        }
        Ok(())
    }

    /// Cancellation is recursive on this child's lineage, but never on siblings.
    /// State becomes Canceled immediately; a still-running tool retains its permit
    /// until it exits cooperatively. No reroll starts on top of live side effects.
    pub(super) fn cancel_tree(
        &self,
        runtime: &AgentRuntime,
        session: &str,
        uid: &str,
        reason: &str,
    ) -> Result<bool, String> {
        let (changed, mut tasks, targets) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| "sub-agent supervisor unavailable")?;
            let root = state
                .entries
                .get(uid)
                .filter(|entry| entry.snapshot.session_id == session)
                .ok_or("sub-agent not found")?;
            let changed = root.snapshot.status == SubAgentStatus::InPending;
            let targets: Vec<String> = state
                .order
                .iter()
                .filter(|target| {
                    state
                        .entries
                        .get(*target)
                        .is_some_and(|entry| entry.snapshot.session_id == session)
                        && ancestor(&state, session, target, uid)
                })
                .cloned()
                .collect();
            let mut tasks = Vec::new();
            for target in &targets {
                if let Some(entry) = state.entries.get_mut(target) {
                    if entry.snapshot.status == SubAgentStatus::InPending {
                        entry.run_token.cancel();
                        entry.snapshot.status = SubAgentStatus::Canceled;
                        entry.snapshot.error = Some(reason.into());
                        entry.snapshot.updated_at_millis = now_millis();
                        invalidate_approvals(entry, ApprovalStatus::Canceled);
                        if let Some(task_uid) = &entry.snapshot.task_uid {
                            tasks.push((entry.snapshot.parent_uid.clone(), task_uid.clone()));
                        }
                    }
                }
            }
            self.changed.notify_all();
            (changed, tasks, targets)
        };
        // Also stop detached tools owned by this subtree, without touching peers.
        for task in runtime.tasks().of_session(session) {
            if targets.contains(&task.parent_agent_id) && !task.is_done() {
                tasks.push((task.parent_agent_id, task.uid));
            }
        }
        for (parent, task_uid) in tasks {
            runtime.cancel_task(session, &parent, &task_uid, reason)?;
        }
        Ok(changed)
    }

    fn reroll(
        &self,
        runtime: &AgentRuntime,
        session: &str,
        parent: &str,
        uid: &str,
    ) -> Result<String, String> {
        {
            let state = self
                .state
                .lock()
                .map_err(|_| "sub-agent supervisor unavailable")?;
            let entry = owned(&state, session, parent, uid)?;
            if entry.snapshot.status == SubAgentStatus::Completed {
                return Err(
                    "Completed sub-agents cannot be rerolled; send a message to continue".into(),
                );
            }
            if state.entries.len() >= MAX_AGENTS {
                return Err("sub-agent record limit reached".into());
            }
        }
        self.cancel_tree(runtime, session, uid, "canceled for reroll")?;
        let until = Instant::now() + Duration::from_secs(5);
        let mut state = self
            .state
            .lock()
            .map_err(|_| "sub-agent supervisor unavailable")?;
        let live_tasks: Vec<String> = runtime
            .tasks()
            .of_session(session)
            .into_iter()
            .filter(|task| ancestor(&state, session, &task.parent_agent_id, uid))
            .map(|task| task.uid)
            .collect();
        while state.entries.get(uid).is_some_and(|entry| entry.active)
            || live_tasks
                .iter()
                .any(|task_uid| runtime.task_worker_active(task_uid))
        {
            if Instant::now() >= until {
                return Err("source is still stopping; retry reroll after its tools exit".into());
            }
            state = self
                .changed
                .wait_timeout(state, Duration::from_millis(20))
                .map_err(|_| "sub-agent wait unavailable")?
                .0;
        }
        let source = owned(&state, session, parent, uid)?;
        let new_uid = runtime.tasks().next_uid("agent");
        let mut preset = source.preset.clone();
        // Keep committed tool exchanges, never replay their side effects. Replace
        // only the delegation identity in the inherited system prompt/checkpoint.
        preset.system_prompt = preset.system_prompt.replacen(
            &format!("Sub-agent UID: {uid}"),
            &format!("Sub-agent UID: {new_uid}"),
            1,
        );
        let checkpoint = source.checkpoint.clone().map(|mut checkpoint| {
            checkpoint.replace_system_prompt(&preset.system_prompt);
            checkpoint
        });
        let mut snapshot = source.snapshot.clone();
        snapshot.uid = new_uid.clone();
        snapshot.status = SubAgentStatus::InPending;
        snapshot.task_uid = None;
        snapshot.task_uids.clear();
        snapshot.round = 0;
        snapshot.output.clear();
        snapshot.error = None;
        snapshot.approvals.clear();
        snapshot.reroll_of = Some(uid.into());
        snapshot.created_at_millis = now_millis();
        snapshot.updated_at_millis = snapshot.created_at_millis;
        state
            .profiles
            .insert((session.into(), new_uid.clone()), preset.clone());
        state.entries.insert(
            new_uid.clone(),
            Entry {
                snapshot,
                run_token: preset.lifetime.clone(),
                preset,
                checkpoint,
                active: false,
                notify_parent: true,
                // A deliberate reroll is never deduplicated into its source.
                idempotency_key: String::new(),
            },
        );
        state.order.push(new_uid.clone());
        drop(state);
        if let Err(error) = self.start(runtime, &new_uid, OutboxAdmission::Try) {
            let mut state = self
                .state
                .lock()
                .map_err(|_| "sub-agent supervisor unavailable")?;
            state.entries.remove(&new_uid);
            state.profiles.remove(&(session.into(), new_uid.clone()));
            state.order.retain(|id| id != &new_uid);
            return Err(error);
        }
        Ok(new_uid)
    }

    pub fn shutdown(&self, runtime: &AgentRuntime) {
        let Ok(_gate) = self.gate.lock() else {
            return;
        };
        let targets = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.stopping = true;
            for profile in state.profiles.values() {
                profile.lifetime.cancel();
            }
            state
                .order
                .iter()
                .filter_map(|uid| state.entries.get(uid))
                .map(|entry| {
                    (
                        entry.snapshot.session_id.clone(),
                        entry.snapshot.uid.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        for (session, uid) in targets {
            let _ = self.cancel_tree(runtime, &session, &uid, "runtime is stopping");
        }
    }
}

fn validate_control(request: &ControlRequest) -> Result<(), String> {
    if request
        .uid
        .as_ref()
        .is_some_and(|uid| uid.trim().is_empty())
    {
        return Err("uid must be nonempty when supplied".into());
    }
    if request
        .approval_id
        .as_ref()
        .is_some_and(|id| id.trim().is_empty())
    {
        return Err("approval_id must be nonempty when supplied".into());
    }
    if request
        .reason
        .as_ref()
        .is_some_and(|reason| reason.len() > 4096)
    {
        return Err("reason exceeds 4096 bytes".into());
    }
    match request.action {
        ControlAction::SendMessage
            if request
                .message
                .as_ref()
                .is_none_or(|message| message.trim().is_empty()) =>
        {
            return Err("send_message requires a nonempty message".into())
        }
        ControlAction::Approval if request.decision.is_none() => {
            return Err("approval requires decision=approve or deny".into())
        }
        ControlAction::Reroll if request.uid.is_none() => {
            return Err("reroll requires a single uid; batch reroll is disabled".into())
        }
        _ => {}
    }
    if request.action != ControlAction::SendMessage && request.message.is_some() {
        return Err("message only applies to send_message".into());
    }
    if request.action != ControlAction::SendMessage && request.delivery != MessageDelivery::Inbox {
        return Err("delivery only applies to send_message".into());
    }
    if request.action != ControlAction::Approval
        && (request.decision.is_some() || request.approval_id.is_some())
    {
        return Err("decision and approval_id only apply to approval".into());
    }
    Ok(())
}

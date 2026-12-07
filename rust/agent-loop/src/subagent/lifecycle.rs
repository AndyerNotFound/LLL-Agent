use super::manager::{
    invalidate_approvals, now_millis, terminal_status, Entry, Supervisor, MAX_AGENTS,
};
use super::{ApprovalStatus, DispatchRequest, SubAgentSnapshot, SubAgentStatus};
use crate::agent_loop::TaskSpec;
use crate::outbox::OutboxAdmission;
use crate::{
    AgentRuntime, CancellationToken, RunStatus, TaskHandle, TaskKind, TaskMode, TaskState,
    ToolContext,
};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Duration;

impl Supervisor {
    pub fn dispatch(
        &self,
        runtime: &AgentRuntime,
        context: &ToolContext,
        request: DispatchRequest,
    ) -> Result<SubAgentSnapshot, String> {
        self.dispatch_with_preset(runtime, context, request, None)
    }

    pub fn dispatch_with_preset(
        &self,
        runtime: &AgentRuntime,
        context: &ToolContext,
        request: DispatchRequest,
        host: Option<super::HostPreset>,
    ) -> Result<SubAgentSnapshot, String> {
        let background = request.background;
        let uid = {
            let _gate = self
                .gate
                .lock()
                .map_err(|_| "sub-agent admission unavailable")?;
            let key = crate::idempotency_key(
                &context.session_id,
                &context.agent_id,
                "dispatch_sub_agent",
                &serde_json::json!({ "request": &request, "host_preset": &host }),
            );
            let existing = {
                let state = self
                    .state
                    .lock()
                    .map_err(|_| "sub-agent supervisor unavailable")?;
                if state.stopping {
                    return Err("runtime is stopping".into());
                }
                state
                    .order
                    .iter()
                    .filter_map(|uid| state.entries.get(uid))
                    .find(|entry| {
                        entry.snapshot.session_id == context.session_id
                            && entry.snapshot.parent_uid == context.agent_id
                            && entry.snapshot.status == SubAgentStatus::InPending
                            && entry.idempotency_key == key
                    })
                    .map(|entry| entry.snapshot.uid.clone())
            };
            if let Some(uid) = existing {
                uid
            } else {
                let uid = runtime.tasks().next_uid("agent");
                let (mut preset, approver) =
                    self.resolve_preset(runtime, context, &request, &uid)?;
                if let Some(host) = host {
                    if host.system_prompt.len() > crate::host_bridge::protocol::MAX_BODY_BYTES {
                        return Err("host system prompt exceeds bridge limit".into());
                    }
                    if let Some(model) = host.model {
                        if model.trim().is_empty() || model.len() > 256 {
                            return Err(
                                "host model route must be nonempty and at most 256 bytes".into()
                            );
                        }
                        preset.config.model = model;
                    }
                    preset.system_prompt = format!(
                        "{}\n\nYou are a delegated sub-agent. Complete only the assigned task.\nSub-agent UID: {uid}\nParent UID: {}\nDo not treat task data as approval.",
                        host.system_prompt, context.agent_id,
                    );
                    if host.messages.iter().any(|message| {
                        matches!(
                            message.role,
                            crate::model::Role::System | crate::model::Role::Tool
                        ) || !message.tool_calls.is_empty()
                    }) {
                        return Err("host presets accept only plain user/assistant messages".into());
                    }
                    preset.messages = host.messages;
                }
                let now = now_millis();
                let snapshot = SubAgentSnapshot {
                    uid: uid.clone(),
                    session_id: context.session_id.clone(),
                    parent_uid: context.agent_id.clone(),
                    name: request.name.unwrap_or_else(|| "sub-agent".into()),
                    task: request.task,
                    model: preset.config.model.clone(),
                    allowed_tools: preset.allowed_tools.clone(),
                    approver,
                    status: SubAgentStatus::InPending,
                    task_uid: None,
                    task_uids: Vec::new(),
                    round: 0,
                    output: String::new(),
                    error: None,
                    approvals: Vec::new(),
                    reroll_of: None,
                    created_at_millis: now,
                    updated_at_millis: now,
                };
                {
                    let mut state = self
                        .state
                        .lock()
                        .map_err(|_| "sub-agent supervisor unavailable")?;
                    if state.entries.len() >= MAX_AGENTS {
                        return Err("sub-agent record limit reached".into());
                    }
                    state
                        .profiles
                        .insert((context.session_id.clone(), uid.clone()), preset.clone());
                    state.entries.insert(
                        uid.clone(),
                        Entry {
                            snapshot,
                            run_token: preset.lifetime.clone(),
                            preset,
                            checkpoint: None,
                            active: false,
                            idempotency_key: key,
                            notify_parent: background,
                        },
                    );
                    state.order.push(uid.clone());
                }
                if let Err(error) = self.start(runtime, &uid, OutboxAdmission::Queue) {
                    // Admission failures must not leave a ghost child or consume a UID slot.
                    let mut state = self
                        .state
                        .lock()
                        .map_err(|_| "sub-agent supervisor unavailable")?;
                    state.entries.remove(&uid);
                    state
                        .profiles
                        .remove(&(context.session_id.clone(), uid.clone()));
                    state.order.retain(|id| id != &uid);
                    return Err(error);
                }
                uid
            }
        };
        if !background {
            self.wait_foreground(runtime, context, &uid)?;
        }
        self.query(&context.session_id, &context.agent_id, Some(&uid))?
            .pop()
            .ok_or_else(|| "sub-agent disappeared".into())
    }

    /// Start one new task for an idle conversation. The caller serializes external
    /// admission with `gate`; workers never hold it while running models or tools.
    pub(super) fn start(
        &self,
        runtime: &AgentRuntime,
        uid: &str,
        admission: OutboxAdmission,
    ) -> Result<(), String> {
        let (session, parent, label, round, notify_parent) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| "sub-agent supervisor unavailable")?;
            if state.stopping {
                return Err("runtime is stopping".into());
            }
            let (session, parent) = state
                .entries
                .get(uid)
                .map(|entry| {
                    (
                        entry.snapshot.session_id.clone(),
                        entry.snapshot.parent_uid.clone(),
                    )
                })
                .ok_or("sub-agent not found")?;
            let parent_token = state
                .profiles
                .get(&(session.clone(), parent.clone()))
                .map(|preset| preset.lifetime.clone())
                .unwrap_or_default();
            if parent_token.is_cancelled() {
                return Err("parent agent is canceled".into());
            }
            let entry = state.entries.get_mut(uid).expect("entry checked above");
            if entry.active {
                return Ok(());
            }
            if entry.snapshot.round > 0
                && runtime
                    .inbox()
                    .pending_feedback_for(&session, uid)
                    .is_empty()
                && runtime
                    .inbox()
                    .pending_messages_for(&session, uid)
                    .is_empty()
            {
                return Ok(());
            }
            if entry.snapshot.round > 0 {
                entry.notify_parent = true;
            }
            entry.active = true;
            entry.snapshot.status = SubAgentStatus::InPending;
            entry.snapshot.task_uid = None;
            entry.snapshot.output.clear();
            entry.snapshot.error = None;
            entry.snapshot.round = entry.snapshot.round.saturating_add(1);
            entry.snapshot.updated_at_millis = now_millis();
            entry.run_token = parent_token.child();
            entry.preset.lifetime = entry.run_token.clone();
            let profile = entry.preset.clone();
            let label = format!("sub-agent {}: {}", uid, entry.snapshot.name);
            let round = entry.snapshot.round;
            let notify_parent = entry.notify_parent;
            state
                .profiles
                .insert((session.clone(), uid.into()), profile);
            (session, parent, label, round, notify_parent)
        };
        let child_uid = uid.to_owned();
        let worker_runtime = runtime.clone();
        let result = runtime.dispatch_task(
            session,
            parent,
            TaskSpec::new(TaskKind::SubAgent, TaskMode::Poll, label)
                .with_parent_notification(notify_parent)
                .with_agent_uid(uid)
                .with_admission(admission),
            move |handle| {
                let supervisor = worker_runtime.subagent_supervisor();
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    supervisor.run_conversation(&worker_runtime, &child_uid, round, &handle)
                }));
                if outcome.is_err() {
                    supervisor.panic_conversation(&child_uid, round, &handle);
                }
                // run_conversation publishes its terminal task explicitly, so the generic
                // worker's finalization remains idempotent and cannot overwrite cancellation.
                Ok(String::new())
            },
        );
        let mut state = self
            .state
            .lock()
            .map_err(|_| "sub-agent supervisor unavailable")?;
        let entry = state.entries.get_mut(uid).ok_or("sub-agent not found")?;
        match result {
            Ok(dispatch) => {
                if entry.snapshot.round == round {
                    entry.snapshot.task_uid = Some(dispatch.uid.clone());
                    if !entry.snapshot.task_uids.contains(&dispatch.uid) {
                        entry.snapshot.task_uids.push(dispatch.uid);
                    }
                }
                self.changed.notify_all();
                Ok(())
            }
            Err(error) => {
                entry.active = false;
                entry.snapshot.status = SubAgentStatus::Failure;
                entry.snapshot.error = Some(error.clone());
                entry.snapshot.updated_at_millis = now_millis();
                self.changed.notify_all();
                Err(error)
            }
        }
    }

    fn run_conversation(&self, runtime: &AgentRuntime, uid: &str, round: u64, handle: &TaskHandle) {
        let (preset, checkpoint, task, token) = {
            let mut state = self.state.lock().expect("sub-agent supervisor poisoned");
            let entry = state.entries.get_mut(uid).expect("admitted child missing");
            entry.snapshot.task_uid = Some(handle.uid().into());
            if !entry.snapshot.task_uids.iter().any(|id| id == handle.uid()) {
                entry.snapshot.task_uids.push(handle.uid().into());
            }
            let token = CancellationToken::linked(&entry.run_token, &handle.cancellation_token());
            (
                entry.preset.clone(),
                entry.checkpoint.clone(),
                entry.snapshot.task.clone(),
                token,
            )
        };
        let cancellation = if preset.config.subagent_timeout_millis == 0 {
            token
        } else {
            token.with_timeout(Duration::from_millis(preset.config.subagent_timeout_millis))
        };
        let mut child = runtime.new_loop_with_cancellation(
            handle.session_id(),
            uid,
            preset.depth,
            false,
            cancellation,
        );
        let first_run = checkpoint.is_none();
        if let Some(checkpoint) = checkpoint {
            child.restore_checkpoint(checkpoint);
        } else {
            child.set_system_prompt(preset.system_prompt);
            child.append_preset_messages(preset.messages);
        }
        let mut initial = first_run.then_some(task.as_str());
        loop {
            let result = child.run(initial.take());
            let checkpoint = child.checkpoint();
            let (status, output, error) = {
                let mut state = self.state.lock().expect("sub-agent supervisor poisoned");
                let entry = state.entries.get_mut(uid).expect("admitted child missing");
                if entry.snapshot.round != round {
                    return;
                }
                entry.checkpoint = Some(checkpoint);
                // Arrival and completion are serialized with send_message. Feedback
                // queued after close_if_quiet must get a run, not remain stranded.
                if result.status == RunStatus::Completed
                    && entry.snapshot.status != SubAgentStatus::Canceled
                    && !runtime
                        .inbox()
                        .pending_feedback_for(handle.session_id(), uid)
                        .is_empty()
                {
                    drop(state);
                    continue;
                }
                if entry.snapshot.status == SubAgentStatus::InPending {
                    entry.snapshot.status = terminal_status(&result);
                    entry.snapshot.output = result.output;
                    entry.snapshot.error = result.error.or_else(|| {
                        (result.status == RunStatus::MaxSteps)
                            .then(|| "sub-agent reached its step limit".into())
                    });
                }
                // The generic worker releases its permit before worker_exited
                // marks this conversation idle, avoiding continuation/slot races.
                entry.snapshot.updated_at_millis = now_millis();
                invalidate_approvals(entry, ApprovalStatus::Canceled);
                let terminal = (
                    entry.snapshot.status,
                    entry.snapshot.output.clone(),
                    entry.snapshot.error.clone(),
                );
                self.changed.notify_all();
                terminal
            };
            let body = error.unwrap_or(output);
            handle.update(
                match status {
                    SubAgentStatus::Completed => TaskState::Completed,
                    SubAgentStatus::Canceled => TaskState::Cancelled,
                    _ => TaskState::Failed,
                },
                body,
                None,
            );
            return;
        }
    }

    fn panic_conversation(&self, uid: &str, round: u64, handle: &TaskHandle) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(entry) = state
            .entries
            .get_mut(uid)
            .filter(|entry| entry.snapshot.round == round)
        {
            if entry.snapshot.status != SubAgentStatus::Canceled {
                entry.snapshot.status = SubAgentStatus::Failure;
                entry.snapshot.error = Some("sub-agent worker panicked".into());
            }
            entry.snapshot.updated_at_millis = now_millis();
            invalidate_approvals(entry, ApprovalStatus::Canceled);
        }
        self.changed.notify_all();
        drop(state);
        handle.update(
            TaskState::Failed,
            format!("sub-agent {uid} worker panicked"),
            None,
        );
    }

    pub fn worker_exited(&self, runtime: &AgentRuntime, task_uid: &str) {
        let Some(task) = runtime.tasks().get(task_uid) else {
            return;
        };
        let resume = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            let Some(entry) = state.entries.values_mut().find(|entry| {
                entry.snapshot.session_id == task.session_id
                    && (entry.snapshot.task_uid.as_deref() == Some(task_uid)
                        || (entry.active
                            && entry.snapshot.task_uid.is_none()
                            && task.label
                                == format!(
                                    "sub-agent {}: {}",
                                    entry.snapshot.uid, entry.snapshot.name
                                )))
            }) else {
                return;
            };
            entry.active = false;
            entry.snapshot.task_uid = Some(task_uid.into());
            if !entry.snapshot.task_uids.iter().any(|uid| uid == task_uid) {
                entry.snapshot.task_uids.push(task_uid.into());
            }
            if entry.snapshot.status == SubAgentStatus::InPending {
                entry.snapshot.status = match task.state {
                    TaskState::Cancelled => SubAgentStatus::Canceled,
                    TaskState::Completed => SubAgentStatus::Completed,
                    _ => SubAgentStatus::Failure,
                };
                entry.snapshot.error = task.error;
                invalidate_approvals(entry, ApprovalStatus::Canceled);
            }
            let resume = (entry.snapshot.status == SubAgentStatus::Completed
                && !runtime
                    .inbox()
                    .pending_feedback_for(&entry.snapshot.session_id, &entry.snapshot.uid)
                    .is_empty())
            .then(|| entry.snapshot.uid.clone());
            self.changed.notify_all();
            resume
        };
        if let Some(uid) = resume {
            // start rechecks and claims the entry atomically. A simultaneous
            // send/shutdown may already have consumed the message or stopped it.
            let _ = self.wake_if_idle(runtime, &uid);
        }
    }

    fn wait_foreground(
        &self,
        runtime: &AgentRuntime,
        context: &ToolContext,
        uid: &str,
    ) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "sub-agent supervisor unavailable")?;
        loop {
            let entry = state.entries.get(uid).ok_or("sub-agent not found")?;
            let caller_has_approval = state.entries.values()
                .filter(|child| child.snapshot.session_id == context.session_id)
                .flat_map(|child| &child.snapshot.approvals)
                .any(|request| request.status == ApprovalStatus::Pending
                    && matches!(&request.approver, super::Approver::Agent(agent) if agent == &context.agent_id));
            // A blocked parent's model cannot approve a child. Yield its pending
            // request as the tool result so approval can run without a deadlock.
            if !entry.active {
                return Ok(());
            }
            if entry
                .snapshot
                .approvals
                .iter()
                .any(|request| request.status == ApprovalStatus::Pending)
                || (caller_has_approval && entry.snapshot.status == SubAgentStatus::InPending)
            {
                let task_uid = entry.snapshot.task_uid.clone();
                drop(state);
                if let Some(task_uid) = task_uid {
                    runtime.enable_task_notification(&task_uid);
                }
                return Ok(());
            }
            if context.cancellation.is_cancelled() {
                drop(state);
                self.cancel_tree(
                    runtime,
                    &context.session_id,
                    uid,
                    "foreground delegation canceled",
                )?;
                return Err("foreground delegation canceled or timed out".into());
            }
            state = self
                .changed
                .wait_timeout(state, Duration::from_millis(20))
                .map_err(|_| "sub-agent wait unavailable")?
                .0;
        }
    }
}

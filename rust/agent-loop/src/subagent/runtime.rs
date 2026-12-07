use super::{
    ApprovalRequest, ControlRequest, ControlResult, DispatchRequest, SubAgentRound,
    SubAgentSnapshot,
};
use crate::{AgentRuntime, ToolContext, ToolRegistry};
use serde_json::Value;

impl AgentRuntime {
    /// Dispatch a new stable conversation, or reuse an identical unfinished one.
    /// Foreground waits until completion or an approval boundary; the latter is
    /// returned as In pending so a waiting parent can make the approval decision.
    pub fn dispatch_subagent(
        &self,
        context: &ToolContext,
        request: DispatchRequest,
    ) -> Result<SubAgentSnapshot, String> {
        self.subagent_supervisor().dispatch(self, context, request)
    }

    /// Trusted host admission. Tool/model requests cannot construct this preset.
    pub fn dispatch_host_subagent(
        &self,
        context: &ToolContext,
        request: DispatchRequest,
        preset: super::HostPreset,
    ) -> Result<SubAgentSnapshot, String> {
        self.subagent_supervisor()
            .dispatch_with_preset(self, context, request, Some(preset))
    }

    pub fn subagent_transcript(
        &self,
        session: &str,
        parent: &str,
        uid: &str,
    ) -> Result<Vec<crate::Message>, String> {
        self.query_subagents(session, parent, Some(uid))?;
        let state = self
            .subagent_supervisor()
            .state
            .lock()
            .map_err(|_| "sub-agent supervisor unavailable")?;
        Ok(state
            .entries
            .get(uid)
            .and_then(|entry| entry.checkpoint.as_ref())
            .map(|checkpoint| checkpoint.messages.clone())
            .unwrap_or_default())
    }

    /// Host supervisors poll this after result publication, including idle ancestors.
    pub(crate) fn wake_subagent_mail(&self, uid: &str) -> Result<(), String> {
        self.subagent_supervisor().wake_if_idle(self, uid)
    }

    /// Read only direct children of this session/parent. Query never consumes mail.
    pub fn query_subagents(
        &self,
        session: &str,
        parent: &str,
        uid: Option<&str>,
    ) -> Result<Vec<SubAgentSnapshot>, String> {
        self.subagent_supervisor().query(session, parent, uid)
    }

    pub fn control_subagents(
        &self,
        session: &str,
        caller: &str,
        request: ControlRequest,
    ) -> Result<Vec<ControlResult>, String> {
        self.subagent_supervisor()
            .control(self, session, caller, request, false)
    }

    /// Trusted host entry point, never exposed as a model-tool argument. This
    /// changes the actor for APPROVAL ONLY: other operations remain parent-scoped.
    pub fn control_subagents_as_user(
        &self,
        session: &str,
        parent: &str,
        request: ControlRequest,
    ) -> Result<Vec<ControlResult>, String> {
        self.subagent_supervisor()
            .control(self, session, parent, request, true)
    }

    pub fn pending_user_approvals(&self, session: &str) -> Vec<ApprovalRequest> {
        self.subagent_supervisor().pending_user_approvals(session)
    }

    /// Read exactly one execution round of a sub-agent by its own task uid.
    ///
    /// A resumed conversation never rewrites an earlier round, so this is the stable way to
    /// read a result whose inbox message was replaced by a newer round.
    pub fn query_subagent_round(
        &self,
        session: &str,
        parent: &str,
        task_uid: &str,
    ) -> Result<SubAgentRound, String> {
        let (uid, round) = self
            .subagent_supervisor()
            .round_owner(session, parent, task_uid)
            .ok_or("task record is not a round of a sub-agent owned by this parent agent")?;
        let task = self
            .tasks()
            .get(task_uid)
            .ok_or("task record not found for this round")?;
        Ok(SubAgentRound {
            uid,
            task_uid: task.uid,
            round: Some(round),
            state: task.state,
            result: task.result,
            error: task.error,
            updated_at_millis: task.updated_at_millis,
        })
    }

    /// One-based round number of an execution record, when it belongs to this parent.
    pub fn subagent_round_number(
        &self,
        session: &str,
        parent: &str,
        task_uid: &str,
    ) -> Option<u64> {
        self.subagent_supervisor()
            .round_owner(session, parent, task_uid)
            .map(|(_, round)| round)
    }

    /// Opt a host-dispatched conversation's execution results into native inbox
    /// delivery. Useful when a foreground result goes to an IPC client rather
    /// than back into the parent model transcript. Idempotent per execution UID.
    pub fn notify_subagent_results(
        &self,
        session: &str,
        parent: &str,
        uid: &str,
    ) -> Result<(), String> {
        let snapshot = self
            .query_subagents(session, parent, Some(uid))?
            .pop()
            .ok_or("sub-agent not found")?;
        for task_uid in snapshot.task_uids {
            if self.tasks().get(&task_uid).is_some_and(|task| {
                task.session_id == session
                    && task.parent_agent_id == parent
                    && task.agent_uid.as_deref() == Some(uid)
            }) {
                self.enable_task_notification(&task_uid);
            }
        }
        Ok(())
    }

    /// Obtain a registered agent's inherited context. AgentLoop construction
    /// registers root addresses; a CLI cannot invent an unregistered parent.
    pub fn subagent_context(&self, session: &str, agent: &str) -> Result<ToolContext, String> {
        let preset = self
            .subagent_supervisor()
            .preset(session, agent)
            .ok_or("parent agent is not registered")?;
        Ok(ToolContext {
            session_id: session.into(),
            agent_id: agent.into(),
            depth: preset.depth,
            foreground: preset.parent.is_none(),
            config: preset.config,
            tasks: self.tasks().clone(),
            inbox: self.inbox().clone(),
            runtime: self.clone(),
            cancellation: preset.lifetime.child(),
        })
    }

    /// Stop admission and cooperatively cancel the full managed tree. Task slots
    /// remain held until workers and already-started tools have really exited.
    pub fn cancel_all_subagents(&self) {
        self.subagent_supervisor().shutdown(self);
    }

    pub(crate) fn is_managed_subagent(&self, session: &str, agent: &str) -> bool {
        self.subagent_supervisor().is_managed(session, agent)
    }

    pub(crate) fn enable_task_notification(&self, task_uid: &str) {
        let _ = self
            .tasks()
            .update(task_uid, |task| task.notify_parent = true);
        // If completion raced the foreground approval boundary, publish the
        // existing terminal snapshot now. Inbox deduplicates it per task UID.
        if let Some(task) = self.tasks().get(task_uid).filter(|task| task.is_done()) {
            self.inbox().publish_terminal_for_agent(
                crate::TaskSnapshot::from(&task),
                task.agent_uid.as_deref(),
            );
        }
    }

    pub(crate) fn agent_tools(&self, session: &str, agent: &str) -> ToolRegistry {
        self.subagent_supervisor()
            .preset(session, agent)
            .map(|preset| {
                if preset.parent.is_none() {
                    self.tools().clone()
                } else {
                    self.tools().restricted(&preset.allowed_tools)
                }
            })
            .unwrap_or_else(|| {
                if agent.starts_with("agent-") {
                    ToolRegistry::new()
                } else {
                    self.tools().clone()
                }
            })
    }

    pub(crate) fn tool_allowed(&self, session: &str, agent: &str, name: &str) -> bool {
        self.subagent_supervisor().preset(session, agent).map_or(
            !agent.starts_with("agent-"),
            |preset| {
                preset.parent.is_none() || preset.allowed_tools.iter().any(|tool| tool == name)
            },
        )
    }

    pub(crate) fn scope_subagent_schemas(
        &self,
        schemas: &mut [Value],
        config: &crate::AgentConfig,
    ) {
        for schema in schemas {
            if schema.pointer("/function/name").and_then(Value::as_str)
                != Some("dispatch_sub_agent")
            {
                continue;
            }
            if let Some(properties) = schema
                .pointer_mut("/function/parameters/properties")
                .and_then(Value::as_object_mut)
            {
                if config.subagent_model_selection {
                    if let Some(model) = properties.get_mut("model").and_then(Value::as_object_mut)
                    {
                        model.insert(
                            "enum".into(),
                            serde_json::json!(self.model().available_routes()),
                        );
                    }
                } else {
                    properties.remove("model");
                }
                if !config.subagent_tool_approval {
                    properties.remove("approver");
                }
            }
        }
    }
}

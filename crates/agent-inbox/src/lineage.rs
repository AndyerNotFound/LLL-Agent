use std::path::Path;

use crate::{AgentAddress, AgentInbox, InboxConfig, InboxError, approval::ApprovalSender};

/// A trusted capability for creating children whose approver is this factory's
/// parent. Models and tool arguments cannot select a different approval inbox.
/// Each generation can create its own factory, with the same direct-parent rule.
///
/// The application is responsible for unique agent IDs within the session.
/// A factory does not keep the parent alive: an unavailable parent routes an
/// approval request to the user rather than silently authorizing a call.
#[derive(Clone)]
pub struct ChildInboxFactory {
    parent: AgentAddress,
    approvals: ApprovalSender,
}

impl ChildInboxFactory {
    pub(crate) fn new(parent: AgentAddress, approvals: ApprovalSender) -> Self {
        Self { parent, approvals }
    }

    pub fn create(&self, agent_id: &str, config: InboxConfig) -> Result<AgentInbox, InboxError> {
        self.create_in(agent_id, config, std::env::temp_dir())
    }

    /// Creates a child using an application-owned directory for temporary spills.
    pub fn create_in(
        &self,
        agent_id: &str,
        config: InboxConfig,
        spill_dir: impl AsRef<Path>,
    ) -> Result<AgentInbox, InboxError> {
        if agent_id == self.parent.agent_id() {
            return Err(InboxError::SameAgentId);
        }
        let address = AgentAddress::new(self.parent.session_id(), agent_id)?;
        Ok(AgentInbox::new_in(address, config, spill_dir)?.with_parent(self.approvals.clone()))
    }
}

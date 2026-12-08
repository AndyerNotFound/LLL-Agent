//! Host control of a managed tree. Host commands never enter model tool arguments.

use super::channel::Channel;
use super::protocol::{BridgeFrame, HostFrame};
use crate::subagent::{HostPreset, SubAgentSnapshot};
use crate::{AgentRuntime, CancellationToken};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubAgentReply {
    pub request_id: String,
    #[serde(default)]
    pub agents: Vec<SubAgentSnapshot>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubAgentEvent {
    pub agent: SubAgentSnapshot,
    /// Archival transcript, never a request to replay tool effects.
    #[serde(default)]
    pub messages: Vec<crate::Message>,
}

pub(super) struct HostSubAgents {
    runtime: AgentRuntime,
    session: String,
    root: String,
    enabled: bool,
    seen: HashMap<String, String>,
    lifetime: CancellationToken,
}

impl HostSubAgents {
    pub fn new(runtime: AgentRuntime, session: String, root: String, enabled: bool) -> Self {
        let lifetime = CancellationToken::default();
        // Register the root even when the host retains its own foreground loop.
        let _root = runtime.new_loop_with_cancellation(&session, &root, 0, true, lifetime.clone());
        Self {
            runtime,
            session,
            root,
            enabled,
            seen: HashMap::new(),
            lifetime,
        }
    }

    pub fn command(&mut self, channel: &Arc<Channel>, frame: HostFrame) {
        let (request_id, result) = match frame {
            HostFrame::Dispatch {
                request_id,
                parent_uid,
                request,
                preset,
            } => {
                let parent = parent_uid.unwrap_or_else(|| self.root.clone());
                let result = self.dispatch(&parent, request, preset);
                (request_id, result)
            }
            HostFrame::Query {
                request_id,
                parent_uid,
                uid,
            } => {
                let parent = parent_uid.unwrap_or_else(|| self.root.clone());
                (
                    request_id,
                    self.runtime
                        .query_subagents(&self.session, &parent, uid.as_deref()),
                )
            }
            HostFrame::Control {
                request_id,
                parent_uid,
                request,
            } => {
                let parent = parent_uid.unwrap_or_else(|| self.root.clone());
                let mut request = request;
                if request.action == crate::subagent::ControlAction::Reroll {
                    request.defer_start = true;
                }
                let uid = request.uid.clone();
                let result = self
                    .runtime
                    .control_subagents_as_user(&self.session, &parent, request)
                    .and_then(|results| {
                        if let Some(error) = results.iter().find_map(|result| result.error.clone()) {
                            return Err(error);
                        }
                        let target = results
                            .iter()
                            .find_map(|result| result.new_uid.as_deref())
                            .or(uid.as_deref());
                        self.runtime
                            .query_subagents(&self.session, &parent, target)
                    });
                (request_id, result)
            }
            _ => return,
        };
        let reply = match result {
            Ok(agents) => SubAgentReply {
                request_id,
                agents,
                error: None,
            },
            Err(error) => SubAgentReply {
                request_id,
                agents: Vec::new(),
                error: Some(error),
            },
        };
        let _ = channel.send(&BridgeFrame::SubAgentReply(reply));
    }

    fn dispatch(
        &self,
        parent: &str,
        mut request: crate::subagent::DispatchRequest,
        preset: HostPreset,
    ) -> Result<Vec<SubAgentSnapshot>, String> {
        if !self.enabled {
            return Err("sub-agents are disabled for this session".into());
        }
        // Foreground waiting belongs to the host; never block the control reader.
        request.background = true;
        let context = self.runtime.subagent_context(&self.session, parent)?;
        self.runtime
            .dispatch_host_subagent(&context, request, preset)
            .map(|agent| vec![agent])
    }

    pub fn publish(&mut self, channel: &Arc<Channel>) {
        let mut parents = vec![self.root.clone()];
        let mut visited = std::collections::HashSet::new();
        while let Some(parent) = parents.pop() {
            if !visited.insert(parent.clone()) || visited.len() > 4096 {
                continue;
            }
            // The host owns the root loop; managed ancestors must also wake when
            // a descendant finishes after they have already become idle.
            if parent != self.root {
                let _ = self.runtime.wake_subagent_mail(&parent);
            }
            let Ok(agents) = self.runtime.query_subagents(&self.session, &parent, None) else {
                continue;
            };
            for agent in agents {
                parents.push(agent.uid.clone());
                let Ok(encoded) = serde_json::to_string(&agent) else {
                    continue;
                };
                if self.seen.get(&agent.uid) == Some(&encoded) {
                    continue;
                }
                let messages = if agent.status.is_terminal() {
                    self.runtime
                        .subagent_transcript(&self.session, &parent, &agent.uid)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                if channel
                    .send(&BridgeFrame::SubAgentEvent(Box::new(SubAgentEvent {
                        agent: agent.clone(),
                        messages,
                    })))
                    .is_ok()
                {
                    self.seen.insert(agent.uid.clone(), encoded);
                }
            }
        }
    }
}

impl Drop for HostSubAgents {
    fn drop(&mut self) {
        self.lifetime.cancel();
        self.runtime.cancel_all_subagents();
    }
}

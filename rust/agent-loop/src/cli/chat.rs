//! Interactive chat: the TUI driver and its worker.
//!
//! The agent loop is blocking and owns the conversation state, so it lives on a
//! worker thread. The interface never touches it: it sends messages and
//! decisions, and receives [`Update`] values.
//!
//! # Why the worker owns the agent
//!
//! `AgentLoop::run` takes `&mut self` and does not return until the turn ends.
//! Running it on the interface thread would freeze the screen for the whole
//! turn; running the interface on the worker would make every keypress wait
//! behind a model call. One thread each, channels between them.
//!
//! # Why the interface keeps a runtime clone
//!
//! `run_with_deltas` reports model text and nothing else: a tool that takes
//! twenty seconds would leave the screen blank. The runtime's inbox is shared
//! and cheap to clone, so the interface polls it for tool takes while the worker
//! is busy. That is how a tool line appears the moment the tool finishes rather
//! than when the whole turn does.
//!
//! # Approvals
//!
//! The loop asks through `ApprovalHandler` on the worker. The handler emits
//! [`Update::ApprovalRequested`] and blocks on a reply channel. Every failure
//! path denies: a write must never happen because a channel hiccuped.

use super::tui::{Decision, Host, Update};
use lll_agent_loop::agent::GenericAgent;
use lll_agent_loop::tool::{ApprovalHandler, CancellationToken, ToolApproval};
use lll_agent_loop::{AgentRuntime, RunStatus, TakeKind};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

/// The worker's handle on the interface.
struct Bridge {
    updates: Sender<Update>,
    decisions: Mutex<Receiver<Decision>>,
}

/// What the interface sends to the worker.
enum WorkerMessage {
    Submit(String),
    Stop,
}

/// An approval handler that asks the user.
struct InteractiveApproval {
    bridge: Arc<Bridge>,
}

impl ApprovalHandler for InteractiveApproval {
    fn approve(&self, request: &ToolApproval) -> bool {
        if self
            .bridge
            .updates
            .send(Update::ApprovalRequested {
                name: request.tool_name.clone(),
            })
            .is_err()
        {
            return false;
        }
        let decisions = match self.bridge.decisions.lock() {
            Ok(decisions) => decisions,
            Err(_) => return false,
        };
        match decisions.recv() {
            Ok(Decision::Approve) => true,
            Ok(Decision::Deny(_)) => false,
            // The interface stopped: there is nobody left to ask.
            Err(_) => false,
        }
    }
}

/// A running interactive session.
pub struct Chat {
    /// The interface's side of the message channel.
    host: Box<dyn Host>,
    /// Progress from the worker.
    updates: Receiver<Update>,
    /// The shared runtime, polled for tool results.
    runtime: AgentRuntime,
    session_id: String,
    agent_id: String,
    /// Cancels the live turn without needing the worker's mutable borrow.
    cancellation: CancellationToken,
    /// The worker thread, joined when the interface exits.
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Chat {
    /// Build the agent with the interactive approval handler and start the
    /// worker.
    ///
    /// The handler must be installed during construction: `GenericAgent` has no
    /// way to replace it later, and a handler installed after the first turn
    /// would leave that turn's tools auto-approved.
    pub fn start(source: &super::args::AgentSource) -> Result<Self, String> {
        let (update_tx, update_rx) = mpsc::channel::<Update>();
        let (decision_tx, decision_rx) = mpsc::channel::<Decision>();
        let (message_tx, message_rx) = mpsc::channel::<WorkerMessage>();

        let bridge = Arc::new(Bridge {
            updates: update_tx,
            decisions: Mutex::new(decision_rx),
        });
        let approval: Arc<dyn ApprovalHandler> = Arc::new(InteractiveApproval {
            bridge: Arc::clone(&bridge),
        });

        let mut ready = super::factory::build_with(source, Some(approval))?;
        let runtime = ready.agent.runtime().clone();
        let session_id = ready.agent.agent().session_id().to_owned();
        let agent_id = ready.agent.agent().agent_id().to_owned();
        // Cloned before the move so the interface can abort a turn the worker is
        // blocked inside: `GenericAgent::abort` needs `&self`, which the worker
        // no longer shares.
        let cancellation = ready.agent.agent().cancellation_token();

        let handle = std::thread::Builder::new()
            .name("agent-turn".into())
            .spawn(move || {
                while let Ok(message) = message_rx.recv() {
                    match message {
                        WorkerMessage::Submit(text) => run_turn(&mut ready.agent, &text, &bridge),
                        WorkerMessage::Stop => break,
                    }
                }
                // Leave no child agents running after the interface exits.
                ready.agent.runtime().cancel_all_subagents();
            })
            .map_err(|error| format!("could not start the agent worker: {error}"))?;

        Ok(Self {
            host: Box::new(ChannelHost {
                messages: message_tx,
                decisions: decision_tx,
            }),
            updates: update_rx,
            runtime,
            session_id,
            agent_id,
            cancellation,
            handle: Some(handle),
        })
    }

    /// The interface's handle on the worker.
    ///
    /// One stored object for the whole session: a fresh wrapper per call would
    /// rebuild the channels it forwards to.
    pub fn host(&mut self) -> &mut dyn Host {
        self.host.as_mut()
    }

    /// Progress from the worker.
    ///
    /// Returned by value because the interface holds it for the whole session
    /// while the `Chat` stays mutable for `poll_tools`.
    pub fn take_updates(&mut self) -> Receiver<Update> {
        // A receiver cannot be cloned, so the field is swapped for a closed
        // channel: a second call yields a channel that reports disconnect and
        // the interface exits, which is the right outcome for a second call.
        let (_dead_tx, dead_rx) = mpsc::channel();
        std::mem::replace(&mut self.updates, dead_rx)
    }

    /// Cancel the live turn.
    pub fn abort(&self) {
        self.cancellation.cancel();
    }

    /// Collect tool results the worker produced since the last call.
    ///
    /// Speech takes are skipped: the same text already arrived as deltas, and
    /// showing both would duplicate every answer.
    pub fn poll_tools(&self) -> Vec<Update> {
        let takes = self
            .runtime
            .inbox()
            .drain_takes_for(&self.session_id, &self.agent_id);
        takes
            .into_iter()
            .filter(|take| take.kind == TakeKind::ToolResult)
            .filter_map(|take| {
                let name = take.tool?;
                // `render` prefixes the body with `OK:` or `ERROR:`, which is
                // how a failure is distinguishable here.
                let is_error = take.text.starts_with("ERROR:");
                Some(Update::ToolFinished {
                    name,
                    output: take.text,
                    is_error,
                })
            })
            .collect()
    }

    /// Ask the worker to stop after its current turn, then wait for it.
    ///
    /// Called after the interface exits so a half-written file is finished
    /// before the process goes away.
    pub fn shutdown(&mut self) {
        self.cancellation.cancel();
        if let Some(handle) = self.handle.take() {
            // The worker only leaves its receive loop once the sender is gone,
            // so the host is replaced before joining. `Drop` calls this again
            // for the early-return paths; `handle.take()` makes the second call
            // a no-op instead of a second join.
            self.host = Box::new(NullHost);
            let _ = handle.join();
        }
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Run one turn, reporting the outcome.
fn run_turn(agent: &mut GenericAgent, prompt: &str, bridge: &Bridge) {
    let updates = &bridge.updates;
    let result = agent.run_with_deltas(prompt, &mut |delta| {
        // A closed interface is not the model's problem: the turn finishes and
        // the transcript keeps the result.
        let _ = updates.send(Update::Delta(delta.to_owned()));
        Ok(())
    });
    let status = status_name(result.status);
    if status == "error" {
        let _ = updates.send(Update::Failed(
            result
                .error
                .unwrap_or_else(|| "the turn failed without a message".into()),
        ));
        return;
    }
    let _ = updates.send(Update::Finished {
        status: status.to_owned(),
        output: result.output,
    });
}

fn status_name(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Completed => "completed",
        RunStatus::MaxSteps => "max_steps",
        RunStatus::Aborted => "aborted",
        RunStatus::Error => "error",
    }
}

/// The interface's side of the channels.
struct ChannelHost {
    messages: Sender<WorkerMessage>,
    decisions: Sender<Decision>,
}

impl Host for ChannelHost {
    fn submit(&mut self, message: String) {
        let _ = self.messages.send(WorkerMessage::Submit(message));
    }

    fn abort(&mut self) {
        // The worker is inside `run` and cannot read this until the turn ends,
        // so the cancellation token is the only path that stops it promptly.
        // `Chat::abort` covers that; this is the orderly stop for an idle worker.
        let _ = self.messages.send(WorkerMessage::Stop);
    }

    fn decide(&mut self, decision: Decision) {
        let _ = self.decisions.send(decision);
    }
}

/// A host that drops everything, used while shutting down.
struct NullHost;

impl Host for NullHost {
    fn submit(&mut self, _message: String) {}
    fn abort(&mut self) {}
    fn decide(&mut self, _decision: Decision) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approval_is_forwarded_and_a_yes_is_honoured() {
        let (update_tx, update_rx) = mpsc::channel();
        let (decision_tx, decision_rx) = mpsc::channel();
        let handler = InteractiveApproval {
            bridge: Arc::new(Bridge {
                updates: update_tx,
                decisions: Mutex::new(decision_rx),
            }),
        };
        let worker = std::thread::spawn(move || handler.approve(&request()));
        let update = update_rx.recv().expect("an approval request");
        assert_eq!(
            update,
            Update::ApprovalRequested {
                name: "write_file".into()
            }
        );
        decision_tx.send(Decision::Approve).unwrap();
        assert!(worker.join().unwrap());
    }

    #[test]
    fn a_no_is_honoured() {
        let (update_tx, update_rx) = mpsc::channel();
        let (decision_tx, decision_rx) = mpsc::channel();
        let handler = InteractiveApproval {
            bridge: Arc::new(Bridge {
                updates: update_tx,
                decisions: Mutex::new(decision_rx),
            }),
        };
        let worker = std::thread::spawn(move || handler.approve(&request()));
        let _ = update_rx.recv();
        decision_tx
            .send(Decision::Deny("no".into()))
            .unwrap();
        assert!(!worker.join().unwrap());
    }

    #[test]
    fn a_dropped_interface_denies_the_call() {
        let (update_tx, update_rx) = mpsc::channel();
        let (decision_tx, decision_rx) = mpsc::channel();
        let handler = InteractiveApproval {
            bridge: Arc::new(Bridge {
                updates: update_tx,
                decisions: Mutex::new(decision_rx),
            }),
        };
        let worker = std::thread::spawn(move || handler.approve(&request()));
        let _ = update_rx.recv();
        drop(decision_tx);
        assert!(!worker.join().unwrap());
    }

    #[test]
    fn a_closed_update_channel_denies_without_asking() {
        let (update_tx, update_rx) = mpsc::channel();
        drop(update_rx);
        let (_decision_tx, decision_rx) = mpsc::channel();
        let handler = InteractiveApproval {
            bridge: Arc::new(Bridge {
                updates: update_tx,
                decisions: Mutex::new(decision_rx),
            }),
        };
        assert!(!handler.approve(&request()));
    }

    #[test]
    fn a_status_maps_to_a_stable_name() {
        assert_eq!(status_name(RunStatus::Completed), "completed");
        assert_eq!(status_name(RunStatus::MaxSteps), "max_steps");
        assert_eq!(status_name(RunStatus::Aborted), "aborted");
        assert_eq!(status_name(RunStatus::Error), "error");
    }

    #[test]
    fn a_null_host_swallows_everything() {
        let mut host = NullHost;
        host.submit("x".into());
        host.abort();
        host.decide(Decision::Approve);
    }

    fn request() -> ToolApproval {
        ToolApproval {
            session_id: "s".into(),
            agent_id: "a".into(),
            depth: 0,
            tool_name: "write_file".into(),
            arguments: serde_json::json!({}),
        }
    }
}

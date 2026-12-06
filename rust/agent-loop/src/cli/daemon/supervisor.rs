//! The sole owner of the root conversation. Never run model I/O on IPC threads.
use crate::factory::{ROOT, SESSION};
use lll_agent_loop::{AgentRuntime, GenericAgent, RunStatus};
use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub(super) const POLL: Duration = Duration::from_millis(25);

#[derive(Default)]
pub(super) struct State {
    pub(super) running: AtomicBool,
    pub(super) failed: AtomicBool,
    pub(super) runs: AtomicU64,
}

#[derive(Default)]
struct Traffic {
    feedback: HashSet<u64>,
    messages: HashSet<String>,
    status: HashMap<String, (u64, usize)>,
}

impl Traffic {
    fn pending(runtime: &AgentRuntime) -> Self {
        let inbox = runtime.inbox();
        let feedback = inbox
            .pending_feedback_for(SESSION, ROOT)
            .into_iter()
            .map(|event| event.id)
            .collect();
        let messages = inbox
            .pending_messages_for(SESSION, ROOT)
            .into_iter()
            .map(|message| message.uid)
            .collect();
        let mut status = HashMap::new();
        if inbox.pending_status_count() != 0 {
            for task in runtime.tasks().of_session(SESSION) {
                if task.parent_agent_id != ROOT {
                    continue;
                }
                let count = inbox.pending_status_for(&task.uid, SESSION, ROOT);
                if count != 0 {
                    status.insert(task.uid, (task.revision, count));
                }
            }
        }
        Self {
            feedback,
            messages,
            status,
        }
    }

    fn has_new_since(&self, previous: &Self) -> bool {
        !self.feedback.is_subset(&previous.feedback)
            || !self.messages.is_subset(&previous.messages)
            || self.status.iter().any(|(uid, &(revision, count))| {
                previous
                    .status
                    .get(uid)
                    .map_or(true, |&(old_revision, old_count)| {
                        revision > old_revision || count > old_count
                    })
            })
    }
}

pub(super) fn start(
    mut agent: GenericAgent,
    stop: Arc<AtomicBool>,
    state: Arc<State>,
) -> Result<JoinHandle<()>, String> {
    thread::Builder::new()
        .name("lll-root-supervisor".into())
        .spawn(move || {
            let mut attempted = Traffic::default();
            while !stop.load(Ordering::Acquire) && !agent.agent().is_aborted() {
                // Takes are host output, never inputs. The native inbox also caps them
                // while a model run is in progress. Do not log their task/tool text.
                drop(agent.drain_takes());
                let pending = Traffic::pending(agent.runtime());
                let fresh = pending.has_new_since(&attempted);
                // Record BEFORE resume: traffic arriving during a run must still wake
                // the next run. Retained feedback from a failed run is not new work.
                attempted = pending;
                if fresh {
                    state.running.store(true, Ordering::Release);
                    state.runs.fetch_add(1, Ordering::AcqRel);
                    let result = catch_unwind(AssertUnwindSafe(|| agent.resume()));
                    state.running.store(false, Ordering::Release);
                    drop(agent.drain_takes());
                    match result {
                        Ok(result) => state
                            .failed
                            .store(result.status != RunStatus::Completed, Ordering::Release),
                        Err(_) => {
                            state.failed.store(true, Ordering::Release);
                            break;
                        }
                    }
                } else {
                    thread::sleep(POLL);
                }
            }
            agent.abort();
            drop(agent.drain_takes());
            state.running.store(false, Ordering::Release);
        })
        .map_err(|_| "could not start the root supervisor".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lll_agent_loop::model::ModelFailureKind;
    use lll_agent_loop::{
        AgentConfig, FeedbackAction, FeedbackDelivery, FeedbackSpec, Message, ModelClient,
        ModelFailure, Reply, ToolRegistry,
    };
    use serde_json::{json, Value};
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    struct Failing(Arc<AtomicUsize>);
    impl ModelClient for Failing {
        fn complete(
            &self,
            _: &[Message],
            _: &[Value],
            _: &AgentConfig,
        ) -> Result<Reply, ModelFailure> {
            self.0.fetch_add(1, Ordering::AcqRel);
            Err(ModelFailure::new(
                ModelFailureKind::Fatal,
                "private diagnostic",
            ))
        }
    }

    #[test]
    fn retained_feedback_does_not_spin_and_new_feedback_wakes_again() {
        let calls = Arc::new(AtomicUsize::new(0));
        let agent = GenericAgent::builder(AgentConfig {
            max_retries: 0,
            ..AgentConfig::default()
        })
        .model(Arc::new(Failing(calls.clone())))
        .tools(ToolRegistry::new())
        .session(SESSION)
        .agent(ROOT)
        .build()
        .unwrap();
        let runtime = agent.runtime().clone();
        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new(State::default());
        let thread = start(agent, stop.clone(), state.clone()).unwrap();
        let deliver = || {
            runtime
                .feedback()
                .deliver(FeedbackAction::new(
                    FeedbackSpec::new(SESSION, ROOT, "test", json!({"text":"queued"})),
                    FeedbackDelivery::Inbox,
                ))
                .unwrap()
        };
        deliver();
        let deadline = Instant::now() + Duration::from_secs(2);
        while state.runs.load(Ordering::Acquire) < 1 && Instant::now() < deadline {
            thread::sleep(POLL);
        }
        thread::sleep(Duration::from_millis(150));
        let first = calls.load(Ordering::Acquire);
        deliver();
        let deadline = Instant::now() + Duration::from_secs(2);
        while state.runs.load(Ordering::Acquire) < 2 && Instant::now() < deadline {
            thread::sleep(POLL);
        }
        stop.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !thread.is_finished() && Instant::now() < deadline {
            thread::sleep(POLL);
        }
        assert!(thread.is_finished());
        thread.join().unwrap();
        assert_eq!(first, 1);
        assert_eq!(calls.load(Ordering::Acquire), 2);
        assert_eq!(state.runs.load(Ordering::Acquire), 2);
    }

    #[test]
    fn status_and_terminal_identity_changes_wake_but_unchanged_queues_do_not() {
        let mut first = Traffic::default();
        first.messages.insert("internal-task-1".into());
        first.status.insert("linear-task".into(), (1, 1));
        assert!(first.has_new_since(&Traffic::default()));
        assert!(!first.has_new_since(&first));
        let mut next = Traffic::default();
        next.messages.insert("internal-task-2".into());
        next.status.insert("linear-task".into(), (2, 1));
        assert!(next.has_new_since(&first));
    }
}

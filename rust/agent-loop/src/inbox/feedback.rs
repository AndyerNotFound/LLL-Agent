use crate::context_compactor::ContextCompactor;
use crate::feedback::{FeedbackDelivery, FeedbackError, FeedbackEvent, FeedbackId, VirtualTick};
use crate::model::Message;
use crate::tool::CancellationToken;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

type Address = (String, String);
type Order = (FeedbackDelivery, VirtualTick, FeedbackId);

#[derive(Clone, Default)]
pub(crate) struct PriorityInbox(Arc<PriorityState>);

#[derive(Default)]
struct PriorityState {
    last_id: AtomicU64,
    lanes: Mutex<HashMap<Address, Lane>>,
}

#[derive(Default)]
struct Lane {
    ready: BTreeMap<Order, Arc<Observation>>,
    active: Option<ActiveAttempt>,
    running_tools: usize,
    running: bool,
}

impl Lane {
    fn interrupt_pending(&self) -> bool {
        self.ready
            .first_key_value()
            .is_some_and(|(key, _)| key.0 == FeedbackDelivery::Interrupt)
    }
}

struct ActiveAttempt {
    token: CancellationToken,
    interrupted: bool,
}

struct Observation {
    event: FeedbackEvent,
    message: Message,
    tokens: usize,
}

fn prune(lanes: &mut HashMap<Address, Lane>, address: &Address) {
    if lanes
        .get(address)
        .is_some_and(|lane| !lane.running && lane.running_tools == 0 && lane.ready.is_empty())
    {
        lanes.remove(address);
    }
}

impl PriorityInbox {
    pub(crate) fn allocate(&self, count: u64) -> Result<FeedbackId, FeedbackError> {
        let last_id = &self.0.last_id;
        let mut last = last_id.load(Ordering::Relaxed);
        loop {
            let next = last.checked_add(count).ok_or(FeedbackError::IdExhausted)?;
            match last_id.compare_exchange_weak(last, next, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(previous) => return Ok(previous),
                Err(current) => last = current,
            }
        }
    }

    pub(crate) fn enqueue(&self, events: Vec<(FeedbackDelivery, FeedbackEvent)>) {
        let entries = events
            .into_iter()
            .map(|(mode, event)| {
                let message = event.clone().into_message();
                let tokens = ContextCompactor::message_tokens(&message);
                (
                    mode,
                    Arc::new(Observation {
                        event,
                        message,
                        tokens,
                    }),
                )
            })
            .collect::<Vec<_>>();
        let mut lanes = self.0.lanes.lock().expect("feedback inbox poisoned");
        for (mode, item) in entries {
            let address = (
                item.event.spec.session_id.clone(),
                item.event.spec.agent_id.clone(),
            );
            let lane = lanes.entry(address).or_default();
            let key = (mode, item.event.due_at, item.event.id);
            lane.ready.insert(key, item);
            if mode == FeedbackDelivery::Interrupt {
                if let Some(active) = &mut lane.active {
                    active.interrupted = true;
                    active.token.cancel();
                }
            }
        }
    }

    pub(crate) fn pending(&self, session_id: &str, agent_id: &str) -> Vec<FeedbackEvent> {
        let address = (session_id.to_owned(), agent_id.to_owned());
        let lanes = self.0.lanes.lock().expect("feedback inbox poisoned");
        lanes.get(&address).map_or_else(Vec::new, |lane| {
            lane.ready.values().map(|item| item.event.clone()).collect()
        })
    }

    pub(crate) fn discard(&self, session_id: &str, agent_id: &str, id: FeedbackId) -> bool {
        let address = (session_id.to_owned(), agent_id.to_owned());
        let mut lanes = self.0.lanes.lock().expect("feedback inbox poisoned");
        let Some(lane) = lanes.get_mut(&address) else {
            return false;
        };
        if lane.active.is_some() {
            return false;
        }
        let Some(key) = lane.ready.keys().find(|key| key.2 == id).copied() else {
            return false;
        };
        lane.ready.remove(&key);
        prune(&mut lanes, &address);
        true
    }

    pub(crate) fn tool_blocked(
        &self,
        session_id: &str,
        agent_id: &str,
        cancellation: &CancellationToken,
    ) -> Option<ToolBlocked> {
        let address = (session_id.to_owned(), agent_id.to_owned());
        let lanes = self.0.lanes.lock().expect("feedback inbox poisoned");
        ToolBlocked::check(lanes.get(&address), cancellation)
    }

    pub(crate) fn has_running_tools(&self, session_id: &str, agent_id: &str) -> bool {
        let address = (session_id.to_owned(), agent_id.to_owned());
        self.0
            .lanes
            .lock()
            .expect("feedback inbox poisoned")
            .get(&address)
            .is_some_and(|lane| lane.running_tools != 0)
    }

    /// Recheck after approval and serialize tool admission with feedback delivery.
    pub(crate) fn admit_tool(
        &self,
        session_id: &str,
        agent_id: &str,
        cancellation: &CancellationToken,
    ) -> Result<RunningTool, ToolBlocked> {
        let address = (session_id.to_owned(), agent_id.to_owned());
        let mut lanes = self.0.lanes.lock().expect("feedback inbox poisoned");
        if let Some(reason) = ToolBlocked::check(lanes.get(&address), cancellation) {
            return Err(reason);
        }
        lanes.entry(address.clone()).or_default().running_tools += 1;
        Ok(RunningTool {
            inbox: self.clone(),
            address,
        })
    }

    pub(crate) fn start_run(&self, session_id: &str, agent_id: &str) -> Option<FeedbackRun> {
        let address = (session_id.to_owned(), agent_id.to_owned());
        let mut lanes = self.0.lanes.lock().expect("feedback inbox poisoned");
        let lane = lanes.entry(address.clone()).or_default();
        if lane.running {
            return None;
        }
        lane.running = true;
        Some(FeedbackRun {
            inbox: self.clone(),
            address,
            closed: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn drain(&self, session_id: &str, agent_id: &str) -> Vec<FeedbackEvent> {
        let address = (session_id.to_owned(), agent_id.to_owned());
        let mut lanes = self.0.lanes.lock().expect("feedback inbox poisoned");
        let events = lanes.get_mut(&address).map_or_else(Vec::new, |lane| {
            std::mem::take(&mut lane.ready)
                .into_values()
                .map(|item| item.event.clone())
                .collect()
        });
        prune(&mut lanes, &address);
        events
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ToolBlocked {
    TimedOut,
    Cancelled,
    Interrupt,
}

impl ToolBlocked {
    fn check(lane: Option<&Lane>, cancellation: &CancellationToken) -> Option<Self> {
        if cancellation.is_cancelled() {
            return Some(if cancellation.is_timed_out() {
                Self::TimedOut
            } else {
                Self::Cancelled
            });
        }
        lane.is_some_and(Lane::interrupt_pending)
            .then_some(Self::Interrupt)
    }
}

pub(crate) struct RunningTool {
    inbox: PriorityInbox,
    address: Address,
}

impl Drop for RunningTool {
    fn drop(&mut self) {
        let mut lanes = self.inbox.0.lanes.lock().expect("feedback inbox poisoned");
        let lane = lanes.get_mut(&self.address).expect("tool lane missing");
        lane.running_tools -= 1;
        prune(&mut lanes, &self.address);
    }
}

pub(crate) struct FeedbackRun {
    inbox: PriorityInbox,
    address: Address,
    closed: bool,
}

pub(crate) enum AttemptBlocked {
    Aborted,
    Oversized(FeedbackId),
    ToolStillRunning,
}

pub(crate) enum AttemptVerdict {
    Settled,
    Aborted,
    Interrupted,
}

impl FeedbackRun {
    /// Select a whole, priority-ordered batch and arm cancellation under the same lock.
    /// A reservation stays in the inbox until an attempt commits, so preemption cannot lose it.
    pub(crate) fn begin(
        &mut self,
        parent: &CancellationToken,
        mut budget: usize,
    ) -> Result<FeedbackAttempt<'_>, AttemptBlocked> {
        let state = &self.inbox.0;
        let mut lanes = state.lanes.lock().expect("feedback inbox poisoned");
        if parent.is_cancelled() {
            return Err(AttemptBlocked::Aborted);
        }
        let lane = lanes.get_mut(&self.address).expect("run lane missing");
        // The batch has returned. A remaining tool may have reported a timeout while
        // its body is still running. Leave feedback queued until the host can resume safely.
        if lane.interrupt_pending() && lane.running_tools != 0 {
            return Err(AttemptBlocked::ToolStillRunning);
        }
        let mut selected = Vec::new();
        let mut more = false;
        for (key, item) in &lane.ready {
            if item.tokens > budget {
                if selected.is_empty() {
                    return Err(AttemptBlocked::Oversized(item.event.id));
                }
                more = true;
                break;
            }
            budget -= item.tokens;
            selected.push((*key, item.clone()));
        }
        let token = parent.child();
        lane.active = Some(ActiveAttempt {
            token: token.clone(),
            interrupted: false,
        });
        drop(lanes);
        Ok(FeedbackAttempt {
            run: self,
            token,
            selected,
            more,
            remaining_budget: budget,
            closed: false,
        })
    }

    /// Linearize the idle transition against incoming interrupts.
    pub(crate) fn close_if_quiet(&mut self) -> bool {
        let mut lanes = self.inbox.0.lanes.lock().expect("feedback inbox poisoned");
        let lane = lanes.get_mut(&self.address).expect("run lane missing");
        if lane.interrupt_pending() {
            return false;
        }
        lane.running = false;
        self.closed = true;
        prune(&mut lanes, &self.address);
        true
    }
}

impl Drop for FeedbackRun {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        let mut lanes = self.inbox.0.lanes.lock().expect("feedback inbox poisoned");
        lanes
            .get_mut(&self.address)
            .expect("run lane missing")
            .running = false;
        prune(&mut lanes, &self.address);
    }
}

pub(crate) struct FeedbackAttempt<'a> {
    run: &'a mut FeedbackRun,
    pub(crate) token: CancellationToken,
    selected: Vec<(Order, Arc<Observation>)>,
    pub(crate) more: bool,
    pub(crate) remaining_budget: usize,
    closed: bool,
}

impl FeedbackAttempt<'_> {
    pub(crate) fn messages(&self) -> Vec<Message> {
        self.selected
            .iter()
            .map(|(_, item)| item.message.clone())
            .collect()
    }

    /// The inbox lock linearizes an accepted reply against an arriving interrupt.
    pub(crate) fn finish(mut self, accept: bool, parent: &CancellationToken) -> AttemptVerdict {
        let mut lanes = self
            .run
            .inbox
            .0
            .lanes
            .lock()
            .expect("feedback inbox poisoned");
        let lane = lanes.get_mut(&self.run.address).expect("run lane missing");
        let active = lane.active.take().expect("model attempt missing");
        self.closed = true;
        if parent.is_cancelled() {
            return AttemptVerdict::Aborted;
        }
        if active.interrupted {
            return AttemptVerdict::Interrupted;
        }
        if accept {
            for (key, _) in &self.selected {
                lane.ready.remove(key);
            }
        }
        AttemptVerdict::Settled
    }
}

impl Drop for FeedbackAttempt<'_> {
    fn drop(&mut self) {
        if !self.closed {
            let mut lanes = self
                .run
                .inbox
                .0
                .lanes
                .lock()
                .expect("feedback inbox poisoned");
            if let Some(active) = lanes
                .get_mut(&self.run.address)
                .expect("run lane missing")
                .active
                .take()
            {
                active.token.cancel();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feedback::FeedbackSpec;
    use serde_json::Value;

    fn enqueue_interrupt(inbox: &PriorityInbox) {
        inbox.enqueue(vec![(
            FeedbackDelivery::Interrupt,
            FeedbackEvent {
                id: inbox.allocate(1).unwrap() + 1,
                due_at: 0,
                spec: FeedbackSpec::new("s", "a", "fixture", Value::Null),
            },
        )]);
    }

    #[test]
    fn interrupt_waits_for_an_admitted_tool_that_outlived_its_batch() {
        let inbox = PriorityInbox::default();
        let token = CancellationToken::default();
        let mut run = inbox.start_run("s", "a").unwrap();
        let tool = inbox.admit_tool("s", "a", &token).ok().unwrap();
        enqueue_interrupt(&inbox);

        assert!(matches!(
            run.begin(&token, 100),
            Err(AttemptBlocked::ToolStillRunning)
        ));
        assert_eq!(inbox.pending("s", "a").len(), 1);
        drop(run);

        // A later run still cannot consume the interruption until the worker exits.
        let mut run = inbox.start_run("s", "a").unwrap();
        assert!(matches!(
            run.begin(&token, 100),
            Err(AttemptBlocked::ToolStillRunning)
        ));
        drop(tool);
        let attempt = run.begin(&token, 100).ok().unwrap();
        assert_eq!(attempt.messages().len(), 1);
        assert!(matches!(
            attempt.finish(true, &token),
            AttemptVerdict::Settled
        ));
        assert!(inbox.pending("s", "a").is_empty());
    }

    #[test]
    fn host_abort_wins_over_a_queued_interrupt_at_reply_commit() {
        let inbox = PriorityInbox::default();
        let token = CancellationToken::default();
        enqueue_interrupt(&inbox);
        let mut run = inbox.start_run("s", "a").unwrap();
        let attempt = run.begin(&token, 100).ok().unwrap();
        enqueue_interrupt(&inbox);
        assert!(attempt.token.is_cancelled());
        assert!(!token.is_cancelled());
        token.cancel();
        assert!(matches!(
            attempt.finish(true, &token),
            AttemptVerdict::Aborted
        ));
        assert_eq!(inbox.pending("s", "a").len(), 2);
    }
}

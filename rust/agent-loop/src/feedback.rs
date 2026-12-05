//! Host-controlled observations on a virtual clock.
//!
//! The clock starts at zero and advances only when the host calls [`Feedback::advance_to`].
//! The host can release due events manually or register rules that release events in response
//! to [`FeedbackSignal`]s. Both modes use the addressed loop's priority inbox. An interrupt also
//! cancels the current, uncommitted model attempt and prevents new tool admissions until it is
//! delivered. An accepted reply commits each observation once to the conversation. The host
//! starts a new run if the loop is idle.
//!
//! ```
//! use lll_agent_loop::{Feedback, FeedbackSpec};
//! use serde_json::json;
//!
//! let feedback = Feedback::new();
//! let id = feedback.schedule(
//!     10,
//!     FeedbackSpec::new("session", "agent", "sensor", json!({"value": 42})),
//! )?;
//! assert!(feedback.ready_for("session", "agent").is_empty());
//! feedback.advance_to(10)?;
//! assert_eq!(feedback.ready_for("session", "agent")[0].id, id);
//! assert_eq!(feedback.release_for("session", "agent", &[id]), 1);
//! # Ok::<(), lll_agent_loop::FeedbackError>(())
//! ```

mod trigger;

use self::trigger::FeedbackRules;
pub use self::trigger::{FeedbackAction, FeedbackSignal};
use crate::inbox::PriorityInbox;
use crate::model::{Message, Role};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};

/// A logical time coordinate. The host defines what a tick represents.
pub type VirtualTick = u64;

/// Admission order within one feedback queue. IDs start at one and are never reused.
pub type FeedbackId = u64;

/// How a released observation interacts with active work. Both modes take priority over
/// pending ordinary messages. Interrupts precede queued observations within the inbox. Within
/// each mode, events are ordered by due tick and then ID.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum FeedbackDelivery {
    /// Cooperatively cancel an active model attempt and start again at a safe boundary.
    Interrupt,
    /// Take effect at the next model step without cancelling active work. If the run
    /// finishes before the next step, the event stays queued until a host starts a run.
    #[default]
    Inbox,
}

/// An observation's address, origin, optional causal reference, and host-supplied data.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FeedbackSpec {
    pub session_id: String,
    pub agent_id: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    pub payload: Value,
}

impl FeedbackSpec {
    pub fn new(
        session_id: impl Into<String>,
        agent_id: impl Into<String>,
        source: impl Into<String>,
        payload: Value,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            agent_id: agent_id.into(),
            source: source.into(),
            correlation_id: None,
            payload,
        }
    }

    pub fn with_correlation_id(mut self, id: impl Into<String>) -> Self {
        self.correlation_id = Some(id.into());
        self
    }
}

/// A scheduled observation with its virtual delivery time and queue-assigned ID.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FeedbackEvent {
    pub id: FeedbackId,
    pub due_at: VirtualTick,
    #[serde(flatten)]
    pub spec: FeedbackSpec,
}

impl FeedbackEvent {
    pub(crate) fn into_message(self) -> Message {
        Message::user(serde_json::json!({"feedback": self}).to_string())
    }

    /// Recognize the compact envelope produced by `into_message` when summarizing history.
    pub(crate) fn is_message(message: &Message) -> bool {
        message.role == Role::User
            && message
                .content
                .as_deref()
                .is_some_and(|content| content.starts_with(r#"{"feedback":"#))
    }
}

/// Failure to advance the virtual clock or admit an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedbackError {
    ClockRewind {
        now: VirtualTick,
        requested: VirtualTick,
    },
    IdExhausted,
}

impl fmt::Display for FeedbackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClockRewind { now, requested } => {
                write!(f, "cannot move virtual time from {now} back to {requested}")
            }
            Self::IdExhausted => f.write_str("feedback IDs exhausted"),
        }
    }
}

impl std::error::Error for FeedbackError {}

/// An in-memory feedback queue. Clones share the clock and all addresses.
#[derive(Clone, Default)]
pub struct Feedback {
    inner: Arc<Mutex<FeedbackState>>,
    priority: PriorityInbox,
    rules: FeedbackRules,
}

type PendingEvents = BTreeMap<(VirtualTick, FeedbackId), FeedbackEvent>;

#[derive(Default)]
struct FeedbackState {
    now: VirtualTick,
    sessions: HashMap<String, HashMap<String, PendingEvents>>,
}

impl Feedback {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn with_priority(priority: PriorityInbox) -> Self {
        Self {
            priority,
            ..Self::default()
        }
    }

    pub fn now(&self) -> VirtualTick {
        self.inner.lock().expect("feedback poisoned").now
    }

    /// Advance to an absolute tick. Repeating the current tick is safe.
    pub fn advance_to(&self, tick: VirtualTick) -> Result<(), FeedbackError> {
        let previous = {
            let mut state = self.inner.lock().expect("feedback poisoned");
            if tick < state.now {
                return Err(FeedbackError::ClockRewind {
                    now: state.now,
                    requested: tick,
                });
            }
            std::mem::replace(&mut state.now, tick)
        };
        if tick > previous {
            self.evaluate_at(
                &FeedbackSignal::ClockAdvanced {
                    previous,
                    current: tick,
                },
                tick,
            )?;
        }
        Ok(())
    }

    /// Register a named rule that maps each signal to zero or more observations.
    /// Returns whether it replaced an existing rule. Rules run in name order for each
    /// signal. Concurrent publishers can invoke the same rule concurrently.
    pub fn register_rule(
        &self,
        name: impl Into<String>,
        rule: impl Fn(&FeedbackSignal) -> Vec<FeedbackAction> + Send + Sync + 'static,
    ) -> bool {
        self.rules.register(name.into(), rule)
    }

    pub fn remove_rule(&self, name: &str) -> bool {
        self.rules.remove(name)
    }

    /// Evaluate a host-provided signal, such as a device change or notification, and
    /// release the resulting observations at the current virtual tick.
    pub fn signal(&self, signal: FeedbackSignal) -> Result<Vec<FeedbackId>, FeedbackError> {
        self.evaluate_at(&signal, self.now())
    }

    fn evaluate_at(
        &self,
        signal: &FeedbackSignal,
        tick: VirtualTick,
    ) -> Result<Vec<FeedbackId>, FeedbackError> {
        let actions = self.rules.evaluate(signal);
        if actions.is_empty() {
            return Ok(Vec::new());
        }
        let previous = self.priority.allocate(actions.len() as u64)?;
        let ids: Vec<_> = (previous + 1..=previous + actions.len() as u64).collect();
        self.priority.enqueue(
            actions
                .into_iter()
                .zip(ids.iter().copied())
                .map(|(action, id)| {
                    (
                        action.delivery,
                        FeedbackEvent {
                            id,
                            due_at: tick,
                            spec: action.spec,
                        },
                    )
                })
                .collect(),
        );
        Ok(ids)
    }

    /// Release an event immediately without evaluating a rule or waking an idle loop.
    pub fn deliver(&self, action: FeedbackAction) -> Result<FeedbackId, FeedbackError> {
        let due_at = self.now();
        let id = self.priority.allocate(1)? + 1;
        self.priority.enqueue(vec![(
            action.delivery,
            FeedbackEvent {
                id,
                due_at,
                spec: action.spec,
            },
        )]);
        Ok(id)
    }

    /// Queue an event at an absolute tick. A past or current tick is due immediately.
    pub fn schedule(
        &self,
        due_at: VirtualTick,
        spec: FeedbackSpec,
    ) -> Result<FeedbackId, FeedbackError> {
        let mut state = self.inner.lock().expect("feedback poisoned");
        self.schedule_at(&mut state, due_at, spec)
    }

    /// Queue an event at the current virtual tick.
    pub fn publish(&self, spec: FeedbackSpec) -> Result<FeedbackId, FeedbackError> {
        let mut state = self.inner.lock().expect("feedback poisoned");
        let now = state.now;
        self.schedule_at(&mut state, now, spec)
    }

    /// Copy due events awaiting release, ordered by due tick and then admission order.
    pub fn ready_for(&self, session_id: &str, agent_id: &str) -> Vec<FeedbackEvent> {
        let state = self.inner.lock().expect("feedback poisoned");
        let Some(mailbox) = state
            .sessions
            .get(session_id)
            .and_then(|agents| agents.get(agent_id))
        else {
            return Vec::new();
        };
        mailbox
            .range(..=(state.now, FeedbackId::MAX))
            .map(|(_, event)| event.clone())
            .collect()
    }

    /// Release only due events addressed to this recipient. The return value counts newly
    /// released records. Releasing the same ID again has no effect.
    pub fn release_for(&self, session_id: &str, agent_id: &str, ids: &[FeedbackId]) -> usize {
        self.release_for_with_delivery(session_id, agent_id, ids, FeedbackDelivery::Inbox)
    }

    /// Release due events using the chosen delivery mode. Records can be released once.
    pub fn release_for_with_delivery(
        &self,
        session_id: &str,
        agent_id: &str,
        ids: &[FeedbackId],
        delivery: FeedbackDelivery,
    ) -> usize {
        if ids.is_empty() {
            return 0;
        }
        let ids: HashSet<_> = ids.iter().copied().collect();
        let mut state = self.inner.lock().expect("feedback poisoned");
        let now = state.now;
        let Some(agents) = state.sessions.get_mut(session_id) else {
            return 0;
        };
        let Some(mailbox) = agents.get_mut(agent_id) else {
            return 0;
        };
        let selected: Vec<_> = mailbox
            .range(..=(now, FeedbackId::MAX))
            .filter_map(|(key, _)| ids.contains(&key.1).then_some(*key))
            .collect();
        let count = selected.len();
        if count == 0 {
            return 0;
        }
        let released = selected
            .into_iter()
            .map(|key| {
                (
                    delivery,
                    mailbox.remove(&key).expect("selected event missing"),
                )
            })
            .collect();
        if mailbox.is_empty() {
            agents.remove(agent_id);
            if agents.is_empty() {
                state.sessions.remove(session_id);
            }
        }
        self.priority.enqueue(released);
        count
    }

    fn schedule_at(
        &self,
        state: &mut FeedbackState,
        due_at: VirtualTick,
        spec: FeedbackSpec,
    ) -> Result<FeedbackId, FeedbackError> {
        let id = self.priority.allocate(1)? + 1;
        state
            .sessions
            .entry(spec.session_id.clone())
            .or_default()
            .entry(spec.agent_id.clone())
            .or_default()
            .insert((due_at, id), FeedbackEvent { id, due_at, spec });
        Ok(id)
    }

    #[cfg(test)]
    fn drain_for(&self, session_id: &str, agent_id: &str) -> Vec<FeedbackEvent> {
        self.priority.drain(session_id, agent_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> FeedbackSpec {
        FeedbackSpec::new("session", "agent", "fixture", Value::Null)
    }

    fn ids(events: Vec<FeedbackEvent>) -> Vec<FeedbackId> {
        events.into_iter().map(|event| event.id).collect()
    }

    #[test]
    fn readiness_and_delivery_use_due_tick_then_admission_order() {
        let feedback = Feedback::new();
        let later = feedback.schedule(12, spec()).unwrap();
        let first = feedback.schedule(4, spec()).unwrap();
        let second = feedback.schedule(4, spec()).unwrap();

        feedback.advance_to(3).unwrap();
        assert!(feedback.ready_for("session", "agent").is_empty());
        assert_eq!(feedback.release_for("session", "agent", &[first]), 0);
        feedback.advance_to(4).unwrap();
        assert_eq!(ids(feedback.ready_for("session", "agent")), [first, second]);
        assert!(feedback.drain_for("session", "agent").is_empty());

        feedback.advance_to(12).unwrap();
        assert_eq!(
            ids(feedback.ready_for("session", "agent")),
            [first, second, later]
        );
        assert_eq!(feedback.release_for("session", "agent", &[later]), 1);
        assert_eq!(
            feedback.release_for("session", "agent", &[second, first]),
            2
        );
        assert_eq!(
            ids(feedback.drain_for("session", "agent")),
            [first, second, later]
        );
        assert!(feedback.ready_for("session", "agent").is_empty());
    }

    #[test]
    fn duplicate_releases_and_drains_through_clones_consume_one_record() {
        let feedback = Feedback::new();
        let clone = feedback.clone();
        let selected = feedback.publish(spec()).unwrap();
        let held = feedback.publish(spec()).unwrap();

        std::thread::scope(|scope| {
            let other = scope.spawn(|| clone.release_for("session", "agent", &[selected]));
            let count = feedback.release_for("session", "agent", &[selected, selected]);
            assert_eq!(count + other.join().unwrap(), 1);
        });
        std::thread::scope(|scope| {
            let other = scope.spawn(|| clone.drain_for("session", "agent"));
            let mut delivered = feedback.drain_for("session", "agent");
            delivered.extend(other.join().unwrap());
            assert_eq!(ids(delivered), [selected]);
        });
        assert_eq!(clone.release_for("session", "agent", &[selected]), 0);
        assert_eq!(ids(clone.ready_for("session", "agent")), [held]);
    }

    #[test]
    fn virtual_clock_is_monotonic_and_allows_past_due_observations() {
        let feedback = Feedback::new();
        assert_eq!(feedback.now(), 0);
        feedback.advance_to(VirtualTick::MAX).unwrap();
        feedback.advance_to(VirtualTick::MAX).unwrap();
        assert_eq!(
            feedback.advance_to(0),
            Err(FeedbackError::ClockRewind {
                now: VirtualTick::MAX,
                requested: 0,
            })
        );
        let current = feedback.publish(spec()).unwrap();
        let past = feedback.schedule(5, spec()).unwrap();
        let ready = feedback.ready_for("session", "agent");
        assert_eq!(ready[0].due_at, 5);
        assert_eq!(ready[1].due_at, VirtualTick::MAX);
        assert_eq!(ids(ready), [past, current]);
        assert_eq!(feedback.now(), VirtualTick::MAX);
    }
}

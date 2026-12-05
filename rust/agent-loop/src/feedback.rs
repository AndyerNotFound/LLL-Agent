//! Host-controlled observations on a virtual clock.
//!
//! The clock starts at zero and advances only when the host calls [`Feedback::advance_to`].
//! The host inspects due events with [`Feedback::ready_for`] and selects which ones to release.
//! A running [`AgentLoop`](crate::AgentLoop) appends released events to its history at the next
//! model step boundary. The host starts a new run if the loop is idle.
//! Each released record is appended once. Later steps can still read it as conversation history.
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
}

#[derive(Default)]
struct FeedbackState {
    now: VirtualTick,
    last_id: FeedbackId,
    sessions: HashMap<String, HashMap<String, Mailbox>>,
}

type EventOrder = (VirtualTick, FeedbackId);

#[derive(Default)]
struct Mailbox {
    pending: BTreeMap<EventOrder, FeedbackEvent>,
    released: BTreeMap<EventOrder, FeedbackEvent>,
}

impl Feedback {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn now(&self) -> VirtualTick {
        self.inner.lock().expect("feedback poisoned").now
    }

    /// Advance to an absolute tick. Repeating the current tick is safe.
    pub fn advance_to(&self, tick: VirtualTick) -> Result<(), FeedbackError> {
        let mut state = self.inner.lock().expect("feedback poisoned");
        if tick < state.now {
            return Err(FeedbackError::ClockRewind {
                now: state.now,
                requested: tick,
            });
        }
        state.now = tick;
        Ok(())
    }

    /// Queue an event at an absolute tick. A past or current tick is due immediately.
    pub fn schedule(
        &self,
        due_at: VirtualTick,
        spec: FeedbackSpec,
    ) -> Result<FeedbackId, FeedbackError> {
        self.inner
            .lock()
            .expect("feedback poisoned")
            .schedule(due_at, spec)
    }

    /// Queue an event at the current virtual tick.
    pub fn publish(&self, spec: FeedbackSpec) -> Result<FeedbackId, FeedbackError> {
        let mut state = self.inner.lock().expect("feedback poisoned");
        let now = state.now;
        state.schedule(now, spec)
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
            .pending
            .range(..=(state.now, FeedbackId::MAX))
            .map(|(_, event)| event.clone())
            .collect()
    }

    /// Release only due events addressed to this recipient. The return value counts newly
    /// released records. Releasing the same ID again has no effect.
    pub fn release_for(&self, session_id: &str, agent_id: &str, ids: &[FeedbackId]) -> usize {
        if ids.is_empty() {
            return 0;
        }
        let ids: HashSet<_> = ids.iter().copied().collect();
        let mut state = self.inner.lock().expect("feedback poisoned");
        let now = state.now;
        let Some(mailbox) = state
            .sessions
            .get_mut(session_id)
            .and_then(|agents| agents.get_mut(agent_id))
        else {
            return 0;
        };
        let selected: Vec<_> = mailbox
            .pending
            .range(..=(now, FeedbackId::MAX))
            .filter_map(|(key, _)| ids.contains(&key.1).then_some(*key))
            .collect();
        for key in &selected {
            let event = mailbox.pending.remove(key).expect("selected event missing");
            mailbox.released.insert(*key, event);
        }
        selected.len()
    }

    /// Consume this recipient's released records in due-tick and admission order. The loop
    /// calls this once per step. Provider retries use the same history entry.
    pub(crate) fn drain_for(&self, session_id: &str, agent_id: &str) -> Vec<FeedbackEvent> {
        let mut state = self.inner.lock().expect("feedback poisoned");
        let Some(agents) = state.sessions.get_mut(session_id) else {
            return Vec::new();
        };
        let Some(mailbox) = agents.get_mut(agent_id) else {
            return Vec::new();
        };
        let released = std::mem::take(&mut mailbox.released);
        if mailbox.pending.is_empty() {
            agents.remove(agent_id);
            if agents.is_empty() {
                state.sessions.remove(session_id);
            }
        }
        drop(state);
        released.into_values().collect()
    }
}

impl FeedbackState {
    fn schedule(
        &mut self,
        due_at: VirtualTick,
        spec: FeedbackSpec,
    ) -> Result<FeedbackId, FeedbackError> {
        let id = self
            .last_id
            .checked_add(1)
            .ok_or(FeedbackError::IdExhausted)?;
        let mailbox = self
            .sessions
            .entry(spec.session_id.clone())
            .or_default()
            .entry(spec.agent_id.clone())
            .or_default();
        mailbox
            .pending
            .insert((due_at, id), FeedbackEvent { id, due_at, spec });
        self.last_id = id;
        Ok(id)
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

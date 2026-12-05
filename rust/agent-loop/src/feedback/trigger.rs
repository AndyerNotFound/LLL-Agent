//! Custom trigger definitions and the registry that evaluates them.
//!
//! A [`FeedbackSignal`] is one host-side observation: the virtual clock moved, an agent's
//! context grew, a device value changed, or a notification arrived. A *rule* is a callback
//! that maps a signal to zero or more [`FeedbackAction`]s: a [`FeedbackSpec`] paired with
//! how that observation should be delivered.
//!
//! `FeedbackRules` owns only the name-to-callback map. It never holds that lock while a
//! callback runs, so a rule may register, remove, or evaluate reentrantly, and several
//! threads may evaluate at the same time. Rules run in stable name order over a snapshot
//! taken before the pass, so a rule added or removed mid-pass takes effect on the next
//! call. Combining, debouncing, and per-rule memory stay with the host: a closure captures
//! whatever state its rule needs.

use super::{FeedbackDelivery, FeedbackSpec, VirtualTick};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

/// One host-side observation offered to the rule registry.
#[derive(Clone, Debug, PartialEq)]
pub enum FeedbackSignal {
    /// The virtual clock moved from `previous` to `current`.
    ClockAdvanced {
        previous: VirtualTick,
        current: VirtualTick,
    },
    /// An agent's estimated context changed from `previous` to `current` tokens.
    ContextLength {
        session_id: String,
        agent_id: String,
        previous: usize,
        current: usize,
    },
    /// A host-owned device value changed. `previous` is `None` on the first observation.
    DeviceChange {
        key: String,
        previous: Option<Value>,
        current: Value,
    },
    /// A host-supplied notification with an opaque topic and payload.
    Notification { topic: String, payload: Value },
}

impl FeedbackSignal {
    /// True when this signal crosses `tick` from below: `previous < tick <= current`.
    ///
    /// Only [`FeedbackSignal::ClockAdvanced`] can cross a tick; every other signal returns
    /// `false`.
    pub fn crosses_tick(&self, tick: VirtualTick) -> bool {
        match self {
            Self::ClockAdvanced { previous, current } => rising(*previous, tick, *current),
            _ => false,
        }
    }

    /// True when this signal crosses `tokens` from below: `previous < tokens <= current`.
    ///
    /// Only [`FeedbackSignal::ContextLength`] can cross a token count; every other signal
    /// returns `false`.
    pub fn crosses_context(&self, tokens: usize) -> bool {
        match self {
            Self::ContextLength { previous, current, .. } => rising(*previous, tokens, *current),
            _ => false,
        }
    }
}

/// The rising-crossing test shared by both helpers.
///
/// A threshold counts as crossed when the previous value was still below it and the current
/// value reached it, so a threshold sitting exactly on either endpoint is handled once and a
/// signal that did not move never crosses anything.
fn rising<T: PartialOrd>(previous: T, threshold: T, current: T) -> bool {
    previous < threshold && threshold <= current
}

/// One rule outcome: the observation to deliver and the delivery mode for it.
#[derive(Clone, Debug, PartialEq)]
pub struct FeedbackAction {
    pub spec: FeedbackSpec,
    pub delivery: FeedbackDelivery,
}

impl FeedbackAction {
    pub fn new(spec: FeedbackSpec, delivery: FeedbackDelivery) -> Self {
        Self { spec, delivery }
    }
}

/// A rule callback: a shareable signal-to-actions mapping with no borrowed inputs.
///
/// The alias keeps the long trait-object signature in one place, so the registry map keeps a
/// plain value type.
type Callback = dyn Fn(&FeedbackSignal) -> Vec<FeedbackAction> + Send + Sync + 'static;

/// One registered rule. Cloning shares the same callback.
#[derive(Clone)]
struct Rule(Arc<Callback>);

impl Rule {
    /// Take ownership of a callback and make it shareable.
    fn new<F>(rule: F) -> Self
    where
        F: Fn(&FeedbackSignal) -> Vec<FeedbackAction> + Send + Sync + 'static,
    {
        // Bind through the alias so the unsizing coercion to the trait object is explicit.
        let callback: Arc<Callback> = Arc::new(rule);
        Self(callback)
    }

    /// Invoke the callback. `&dyn Fn` is callable, and no registry lock is held here.
    fn call(&self, signal: &FeedbackSignal) -> Vec<FeedbackAction> {
        let callback: &Callback = &self.0;
        callback(signal)
    }
}

/// The guarded half of the registry: rules keyed by name, iterated in ascending name order.
#[derive(Default)]
struct RuleSet {
    rules: BTreeMap<String, Rule>,
}

impl RuleSet {
    /// Callbacks captured in name order. Taken while the lock is held, then used without it.
    fn snapshot(&self) -> Vec<Rule> {
        self.rules.values().cloned().collect()
    }
}

/// Name-keyed registry of custom trigger rules.
///
/// Clones share one registry, which lets the parent hand a handle to a rule without giving up
/// ownership and keeps registration reentrant from inside a callback.
#[derive(Clone, Default)]
pub(super) struct FeedbackRules {
    rules: Arc<Mutex<RuleSet>>,
}

impl FeedbackRules {
    /// Install `rule` under `name`. Returns `true` when an existing rule was replaced.
    pub(super) fn register(
        &self,
        name: String,
        rule: impl Fn(&FeedbackSignal) -> Vec<FeedbackAction> + Send + Sync + 'static,
    ) -> bool {
        // Drop the replaced closure outside the lock. Its captures can reenter the registry.
        let replaced = self.lock().rules.insert(name, Rule::new(rule));
        replaced.is_some()
    }

    /// Drop the rule named `name`. Returns `true` when a rule was removed.
    pub(super) fn remove(&self, name: &str) -> bool {
        let removed = self.lock().rules.remove(name);
        removed.is_some()
    }

    /// Run every rule once, in ascending name order, and concatenate their actions.
    ///
    /// The registry is snapshotted and unlocked before the first callback runs, so a rule
    /// observes the rule set as it was when the pass started and may reenter the registry
    /// freely.
    pub(super) fn evaluate(&self, signal: &FeedbackSignal) -> Vec<FeedbackAction> {
        // The guard is a temporary in this statement, so it is released here and no lock is
        // held while a callback runs. `flat_map` preserves the snapshot's name order.
        let snapshot = self.lock().snapshot();
        snapshot.iter().flat_map(|rule| rule.call(signal)).collect()
    }

    /// Take the registry lock, recovering from a poisoned mutex: a callback never holds this
    /// lock, so the map itself is still consistent after a panic.
    fn lock(&self) -> MutexGuard<'_, RuleSet> {
        self.rules
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::Duration;

    fn action(source: &str, delivery: FeedbackDelivery) -> FeedbackAction {
        FeedbackAction::new(
            FeedbackSpec::new("session", "agent", source, Value::Null),
            delivery,
        )
    }

    /// A delivery mode built from a flag, so a rule closure reads it without moving it.
    fn delivery_of(interrupt: bool) -> FeedbackDelivery {
        if interrupt {
            FeedbackDelivery::Interrupt
        } else {
            FeedbackDelivery::Inbox
        }
    }

    /// A rule that always emits one action whose spec source is `source`.
    fn rule(
        source: &'static str,
        interrupt: bool,
    ) -> impl Fn(&FeedbackSignal) -> Vec<FeedbackAction> + Send + Sync + 'static {
        move |_: &FeedbackSignal| vec![action(source, delivery_of(interrupt))]
    }

    /// Source names of the actions one pass produced, in emission order.
    fn sources(actions: &[FeedbackAction]) -> Vec<&str> {
        actions
            .iter()
            .map(|action| action.spec.source.as_str())
            .collect()
    }

    fn clock(previous: VirtualTick, current: VirtualTick) -> FeedbackSignal {
        FeedbackSignal::ClockAdvanced { previous, current }
    }

    #[test]
    fn crossing_helpers_follow_the_rising_threshold_rule() {
        let advanced = clock(10, 20);
        assert!(!advanced.crosses_tick(10));
        assert!(advanced.crosses_tick(11));
        assert!(advanced.crosses_tick(20));
        assert!(!advanced.crosses_tick(21));
        assert!(!advanced.crosses_context(11));

        let grown = FeedbackSignal::ContextLength {
            session_id: "session".to_string(),
            agent_id: "agent".to_string(),
            previous: 100,
            current: 250,
        };
        assert!(!grown.crosses_context(100));
        assert!(grown.crosses_context(101));
        assert!(grown.crosses_context(250));
        assert!(!grown.crosses_context(251));
        assert!(!grown.crosses_tick(101));

        let device = FeedbackSignal::DeviceChange {
            key: "battery".to_string(),
            previous: Some(json!(80)),
            current: json!(20),
        };
        let notification = FeedbackSignal::Notification {
            topic: "wake".to_string(),
            payload: json!({"at": 3}),
        };
        assert!(!device.crosses_tick(15));
        assert!(!device.crosses_context(150));
        assert!(!notification.crosses_tick(15));
        assert!(!notification.crosses_context(150));

        // A signal that did not move crosses nothing, including its own coordinate.
        let still = clock(5, 5);
        assert!(!still.crosses_tick(5));
        assert!(!still.crosses_context(5));
    }

    #[test]
    fn registry_replaces_removes_and_evaluates_in_name_order() {
        fn assert_send_sync<T: Send + Sync>(_: &T) {}
        let rules = FeedbackRules::default();
        assert_send_sync(&rules);

        let signal = clock(0, 5);

        assert!(!rules.register("zeta".to_string(), rule("zeta", true)));
        assert!(!rules.register("alpha".to_string(), rule("alpha", false)));
        assert_eq!(sources(&rules.evaluate(&signal)), ["alpha", "zeta"]);

        // Re-registering an existing name replaces it in place, keeping name order.
        assert!(rules.register("alpha".to_string(), rule("alpha-v2", true)));
        assert_eq!(sources(&rules.evaluate(&signal)), ["alpha-v2", "zeta"]);

        assert!(rules.remove("alpha"));
        assert!(!rules.remove("alpha"));
        assert_eq!(sources(&rules.evaluate(&signal)), ["zeta"]);

        // The action keeps the delivery mode its rule chose.
        let actions = rules.evaluate(&signal);
        assert!(matches!(actions[0].delivery, FeedbackDelivery::Interrupt));

        assert!(rules.remove("zeta"));
        assert!(rules.evaluate(&signal).is_empty());
    }

    #[test]
    fn rules_reenter_the_registry_and_run_against_a_snapshot() {
        let rules = FeedbackRules::default();
        let first_pass = Arc::new(AtomicBool::new(true));
        let inner = rules.clone();
        let reentrant = move |signal: &FeedbackSignal| {
            if !matches!(signal, FeedbackSignal::ClockAdvanced { .. }) {
                return Vec::new();
            }
            if first_pass.swap(false, Ordering::SeqCst) {
                // Reentrant read: no registry lock is held while rules run.
                let nested = inner.evaluate(&FeedbackSignal::Notification {
                    topic: "nested".to_string(),
                    payload: Value::Null,
                });
                assert_eq!(sources(&nested), ["beta"]);
                // Reentrant write: the removal lands on the next pass, not this one.
                assert!(inner.remove("beta"));
            }
            vec![action("alpha", FeedbackDelivery::Interrupt)]
        };
        assert!(!rules.register("alpha".to_string(), reentrant));
        assert!(!rules.register("beta".to_string(), rule("beta", false)));

        // Evaluating from another thread proves no lock is held across a callback: a lock
        // held inside `alpha` would deadlock here and hit the timeout instead.
        let (tx, rx) = mpsc::channel();
        let worker = rules.clone();
        let handle = std::thread::spawn(move || {
            let actions = worker.evaluate(&clock(1, 2));
            let _ = tx.send(actions);
        });
        // Inspect the timeout before joining: a deadlocked worker would never finish, so
        // joining first would hang the test instead of failing it.
        let received = rx.recv_timeout(Duration::from_secs(5));
        let actions = match received {
            Ok(actions) => actions,
            Err(RecvTimeoutError::Timeout) => panic!("reentrant evaluation deadlocked"),
            Err(RecvTimeoutError::Disconnected) => panic!("worker sent no result"),
        };
        handle.join().expect("worker panicked while evaluating");
        // `beta` was still in the snapshot for this pass even though `alpha` removed it.
        assert_eq!(sources(&actions), ["alpha", "beta"]);

        // The mid-pass removal is visible from the second pass on.
        assert_eq!(sources(&rules.evaluate(&clock(2, 3))), ["alpha"]);
        assert!(rules.remove("alpha"));
    }
}

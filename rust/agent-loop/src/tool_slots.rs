//! Shared tool-execution budget.
//!
//! One [`ToolSlots`] instance lives on an [`crate::AgentRuntime`], so the root agent
//! and every managed child draw from the same pool: `max_tool_parallelism` bounds the
//! total number of tool bodies running at once, not the number per agent.
//!
//! Three properties matter here:
//!
//! * A call that nests inside an already-admitted tool body must not wait for a slot it
//!   would have to release itself. Nested calls therefore reuse the outer slot and are
//!   tracked with a thread-local depth, mirroring the inline nested batches in
//!   [`crate::tool_loop`].
//! * Waiting is always bounded by the caller's [`CancellationToken`], so a deadline or an
//!   abort ends the wait instead of parking a worker forever.
//! * Acquisition happens *after* approval and *after* the dispatch decision, so a child
//!   waiting on a human approval never holds a slot that its parent needs.
//!
//! Coordination tools (`dispatch_sub_agent`, `control_sub_agent`, `wait_task`) opt out via
//! [`crate::tool::Tool::uses_tool_slot`]: a parent that waits for a child must not occupy
//! the slot that child needs to make progress.

use crate::tool::CancellationToken;
use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

thread_local! {
    /// Slots held by this thread, including nested tool bodies that reuse one slot.
    static DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Why a slot was not granted. Both variants end the tool call instead of running it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlotWait {
    /// The inherited deadline expired while waiting.
    TimedOut,
    /// The caller was cancelled while waiting.
    Cancelled,
}

impl SlotWait {
    pub(crate) fn message(self, tool: &str) -> String {
        match self {
            Self::TimedOut => {
                format!("{tool}: timed out while waiting for a shared tool execution slot")
            }
            Self::Cancelled => {
                format!("{tool}: cancelled while waiting for a shared tool execution slot")
            }
        }
    }
}

/// Counting semaphore for tool bodies. Fair enough for correctness, deliberately simple:
/// waiters re-check cancellation every few milliseconds instead of queuing a ticket.
pub(crate) struct ToolSlots {
    available: Mutex<usize>,
    released: Condvar,
    limit: usize,
}

impl ToolSlots {
    /// Build the budget. Named `with_limit` rather than `new` because it returns a shared
    /// handle instead of an owned value.
    pub(crate) fn with_limit(limit: usize) -> Arc<Self> {
        let limit = limit.max(1);
        Arc::new(Self {
            available: Mutex::new(limit),
            released: Condvar::new(),
            limit,
        })
    }

    /// Number of slots free right now. Includes slots held by nested bodies.
    pub(crate) fn available(&self) -> usize {
        *self
            .available
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn release(&self) {
        {
            let mut available = self
                .available
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            *available = available.saturating_add(1).min(self.limit);
        }
        self.released.notify_one();
    }
}

/// RAII slot. Dropping it returns the budget, also when the tool body panics.
pub(crate) struct ToolSlot {
    /// `None` for a nested call that reuses its thread's outer slot.
    slots: Option<Arc<ToolSlots>>,
    /// Makes the guard thread-bound: the thread-local depth would be wrong otherwise.
    _not_send: PhantomData<*const ()>,
}

impl ToolSlots {
    /// Take one slot, or reuse the slot this thread already holds.
    pub(crate) fn acquire(
        self: &Arc<Self>,
        cancellation: &CancellationToken,
    ) -> Result<ToolSlot, SlotWait> {
        let nested = DEPTH.with(|depth| {
            let current = depth.get();
            depth.set(current.saturating_add(1));
            current > 0
        });
        if nested {
            return Ok(ToolSlot {
                slots: None,
                _not_send: PhantomData,
            });
        }
        let mut available = self
            .available
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        loop {
            if cancellation.is_cancelled() {
                drop(available);
                DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
                return Err(if cancellation.is_timed_out() {
                    SlotWait::TimedOut
                } else {
                    SlotWait::Cancelled
                });
            }
            if *available > 0 {
                *available -= 1;
                return Ok(ToolSlot {
                    slots: Some(self.clone()),
                    _not_send: PhantomData,
                });
            }
            let (guard, _) = self
                .released
                .wait_timeout(available, Duration::from_millis(20))
                .unwrap_or_else(|error| error.into_inner());
            available = guard;
        }
    }
}

impl Drop for ToolSlot {
    fn drop(&mut self) {
        let outermost = DEPTH.with(|depth| {
            let remaining = depth.get().saturating_sub(1);
            depth.set(remaining);
            remaining == 0
        });
        if outermost {
            if let Some(slots) = self.slots.take() {
                slots.release();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn only_one_body_runs_at_a_time_under_a_single_slot() {
        let slots = ToolSlots::with_limit(1);
        let running = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let slots = slots.clone();
            let running = running.clone();
            let peak = peak.clone();
            handles.push(std::thread::spawn(move || {
                let _slot = slots
                    .acquire(&CancellationToken::default())
                    .expect("no cancellation");
                let now = running.fetch_add(1, Ordering::AcqRel) + 1;
                peak.fetch_max(now, Ordering::AcqRel);
                std::thread::sleep(Duration::from_millis(5));
                running.fetch_sub(1, Ordering::AcqRel);
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(peak.load(Ordering::Acquire), 1);
        assert_eq!(slots.available(), 1);
    }

    #[test]
    fn nested_acquisition_reuses_the_outer_slot_instead_of_deadlocking() {
        let slots = ToolSlots::with_limit(1);
        let outer = slots
            .acquire(&CancellationToken::default())
            .expect("no cancellation");
        let inner = slots
            .acquire(&CancellationToken::default())
            .expect("a nested body must not wait for its own slot");
        drop(inner);
        assert_eq!(slots.available(), 0, "the outer body still holds the slot");
        drop(outer);
        assert_eq!(slots.available(), 1);
    }

    #[test]
    fn a_cancelled_wait_returns_without_taking_a_slot() {
        let slots = ToolSlots::with_limit(1);
        let held = slots
            .acquire(&CancellationToken::default())
            .expect("no cancellation");
        let token = CancellationToken::default();
        let waiter = {
            let slots = slots.clone();
            let token = token.clone();
            std::thread::spawn(move || slots.acquire(&token))
        };
        // Give the waiter time to park on the empty budget, then abort it.
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(slots.available(), 0, "the waiter must not have taken a slot");
        token.cancel();
        let outcome = waiter.join().unwrap();
        assert_eq!(outcome.err(), Some(SlotWait::Cancelled));
        drop(held);
        assert_eq!(slots.available(), 1);
    }

    #[test]
    fn a_timeout_ends_the_wait_and_leaves_the_budget_intact() {
        let slots = ToolSlots::with_limit(1);
        let held = slots
            .acquire(&CancellationToken::default())
            .expect("no cancellation");
        let expired = CancellationToken::default().with_timeout(Duration::from_millis(30));
        let outcome = slots.acquire(&expired);
        assert_eq!(outcome.err(), Some(SlotWait::TimedOut));
        assert_eq!(slots.available(), 0);
        drop(held);
        assert_eq!(slots.available(), 1);
    }
}

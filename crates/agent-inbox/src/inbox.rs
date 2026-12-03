use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard, Weak},
    time::{Duration, Instant},
};

use uuid::Uuid;

use crate::{
    AgentAddress, AgentPhase, HistoryMessage, HistoryStore, InboxConfig, InboxError, ToolCallId,
    ToolOutcome, ToolRequest,
    model::{MAX_MESSAGES, MAX_PAYLOAD_BYTES},
    queue::{Batch, Queue},
};

struct Shared {
    queue: Mutex<Option<Queue>>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Option<Queue>> {
        self.queue.lock().expect("inbox lock poisoned")
    }

    fn close(&self) {
        let queue = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.changed.notify_one();
        drop(queue);
    }
}

struct PendingDelivery {
    batch: Batch,
    attempted_at: Option<Instant>,
}

/// The sole receiver for an agent. A blocking receive belongs on the agent loop's
/// worker thread. Producers can enqueue while the receiver is generating, dispatching,
/// or committing a previously selected delivery.
pub struct AgentInbox {
    address: AgentAddress,
    phase: AgentPhase,
    shared: Arc<Shared>,
    pending: Option<PendingDelivery>,
    retry_delay: Duration,
}

impl AgentInbox {
    pub fn new(address: AgentAddress, config: InboxConfig) -> Result<Self, InboxError> {
        if !(1..=MAX_MESSAGES).contains(&config.max_messages)
            || !(1..=MAX_PAYLOAD_BYTES).contains(&config.max_payload_bytes)
            || config.history_retry_delay.is_zero()
        {
            return Err(InboxError::InvalidConfig);
        }
        Ok(Self {
            address,
            phase: AgentPhase::Idle,
            shared: Arc::new(Shared {
                queue: Mutex::new(Some(Queue::new(config))),
                changed: Condvar::new(),
            }),
            pending: None,
            retry_delay: config.history_retry_delay,
        })
    }

    /// Give this sender to the trusted user input adapter. Tool workers get a
    /// call-specific [`ToolReplySender`].
    pub fn sender(&self) -> InboxSender {
        InboxSender {
            shared: Arc::downgrade(&self.shared),
        }
    }

    /// Lets the owner of the worker wake and stop a blocked receiver.
    pub fn shutdown_handle(&self) -> InboxShutdown {
        InboxShutdown {
            shared: Arc::downgrade(&self.shared),
        }
    }

    pub fn phase(&self) -> AgentPhase {
        if self.shared.lock().is_none() {
            return AgentPhase::Closed;
        }
        self.phase
    }

    /// A new model request can start once any previous provider batch and its
    /// history write have resolved.
    pub fn begin_generation(&mut self) -> Result<(), InboxError> {
        let state = self.shared.lock();
        let queue = state.as_ref().ok_or(InboxError::Closed)?;
        if self.phase != AgentPhase::Idle {
            return Err(InboxError::WrongPhase);
        }
        if self.pending.is_some() || queue.has_provider_batch() {
            return Err(InboxError::PendingDelivery);
        }
        self.phase = AgentPhase::Generating;
        Ok(())
    }

    /// Atomically reserves a provider reply batch before any tool runs. Each
    /// returned sender can reply only to its original call and inbox instance.
    pub fn begin_tool_batch(
        &mut self,
        requests: &[ToolRequest<'_>],
    ) -> Result<Vec<ToolReplySender>, InboxError> {
        let mut state = self.shared.lock();
        let queue = state.as_mut().ok_or(InboxError::Closed)?;
        if self.phase != AgentPhase::Generating {
            return Err(InboxError::WrongPhase);
        }
        let calls = queue.open_batch(requests)?;
        self.phase = AgentPhase::Dispatching;
        let shared = Arc::downgrade(&self.shared);
        Ok(calls
            .into_iter()
            .map(|call| ToolReplySender {
                shared: shared.clone(),
                call,
            })
            .collect())
    }

    /// Reopens delivery after generation with no tools or after all calls in a
    /// batch have been dispatched. Detached calls without a dispatch receipt or
    /// a queued terminal result produce a dispatch failure. Workers may continue
    /// running after this point.
    pub fn finish_step(&mut self) -> Result<(), InboxError> {
        let mut state = self.shared.lock();
        let queue = state.as_mut().ok_or(InboxError::Closed)?;
        match self.phase {
            AgentPhase::Idle => return Err(InboxError::WrongPhase),
            AgentPhase::Closed => return Err(InboxError::Closed),
            AgentPhase::Generating => {}
            AgentPhase::Dispatching => queue.finish_dispatch(),
        }
        self.phase = AgentPhase::Idle;
        drop(state);
        self.shared.changed.notify_one();
        Ok(())
    }

    /// Claims the next eligible delivery without waiting for input or retry time.
    pub fn try_receive(&mut self) -> Result<Option<Delivery<'_>>, InboxError> {
        if self.prepare_delivery(false)? {
            return Ok(Some(Delivery { owner: self }));
        }
        Ok(None)
    }

    /// Waits for a ready message, a complete provider batch, or a retry deadline.
    pub fn receive(&mut self) -> Result<Delivery<'_>, InboxError> {
        self.prepare_delivery(true)?;
        Ok(Delivery { owner: self })
    }

    /// Discards unread RAM-only state and invalidates senders for this instance.
    pub fn close(&mut self) {
        self.shared.close();
        self.pending = None;
    }

    fn prepare_delivery(&mut self, wait: bool) -> Result<bool, InboxError> {
        let mut state = self.shared.lock();
        loop {
            let Some(queue) = state.as_mut() else {
                self.pending = None;
                return Err(InboxError::Closed);
            };
            if self.phase != AgentPhase::Idle {
                return Err(InboxError::WrongPhase);
            }
            let now = Instant::now();
            let wait_for = if let Some(pending) = &self.pending {
                let remaining = pending.attempted_at.map_or(Duration::ZERO, |at| {
                    self.retry_delay
                        .saturating_sub(now.saturating_duration_since(at))
                });
                if remaining.is_zero() {
                    return Ok(true);
                }
                Some(remaining)
            } else {
                if let Some(batch) = queue.take_next(now) {
                    self.pending = Some(PendingDelivery {
                        batch,
                        attempted_at: None,
                    });
                    return Ok(true);
                }
                queue
                    .next_deadline()
                    .map(|deadline| deadline.saturating_duration_since(now))
            };
            if !wait {
                return Ok(false);
            }
            state = if let Some(duration) = wait_for {
                self.shared
                    .changed
                    .wait_timeout(state, duration)
                    .expect("inbox lock poisoned")
                    .0
            } else {
                self.shared
                    .changed
                    .wait(state)
                    .expect("inbox lock poisoned")
            };
        }
    }
}

impl Drop for AgentInbox {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Clone)]
pub struct InboxSender {
    shared: Weak<Shared>,
}

impl InboxSender {
    /// Enqueues user input. The returned ID identifies an unread message. Full
    /// queues return an error while the caller still owns the input.
    pub fn send_input(&self, payload: &str) -> Result<Uuid, InboxError> {
        enqueue(&self.shared, |queue| queue.push_user(payload))
    }
}

#[derive(Clone)]
pub struct InboxShutdown {
    shared: Weak<Shared>,
}

impl InboxShutdown {
    /// Closes the queue and wakes the receiver. A claimed delivery can finish
    /// its history transaction before the worker stops.
    pub fn close(&self) {
        if let Some(shared) = self.shared.upgrade() {
            shared.close();
        }
    }
}

#[derive(Clone)]
pub struct ToolReplySender {
    shared: Weak<Shared>,
    call: ToolCallId,
}

impl ToolReplySender {
    pub fn call_id(&self) -> &ToolCallId {
        &self.call
    }

    /// Records the detached dispatch receipt. The dispatcher calls this before
    /// `finish_step`, even if the worker has already finished.
    pub fn dispatched(&self) -> Result<(), InboxError> {
        enqueue(&self.shared, |queue| {
            queue.record_dispatch(self.call.uid, true)
        })
    }

    /// Rejects a detached launch and releases its terminal result reservation
    /// if no completion has arrived. A queued completion confirms the launch
    /// and is delivered after the receipt.
    pub fn dispatch_failed(&self) -> Result<(), InboxError> {
        enqueue(&self.shared, |queue| {
            queue.record_dispatch(self.call.uid, false)
        })
    }

    /// Reports a terminal result. An oversized payload can be resubmitted in
    /// smaller form before the deadline using the same sender.
    pub fn complete(&self, outcome: ToolOutcome, payload: &str) -> Result<(), InboxError> {
        enqueue(&self.shared, |queue| {
            queue.record_completion(self.call.uid, outcome, payload)
        })
    }
}

fn enqueue<T>(
    shared: &Weak<Shared>,
    insert: impl FnOnce(&mut Queue) -> Result<T, InboxError>,
) -> Result<T, InboxError> {
    let shared = shared.upgrade().ok_or(InboxError::Closed)?;
    let result = insert(shared.lock().as_mut().ok_or(InboxError::Closed)?)?;
    shared.changed.notify_one();
    Ok(result)
}

/// A selection in delivery. A dropping or failed delivery becomes unread again
/// with the same message IDs after the retry delay.
#[must_use]
pub struct Delivery<'a> {
    owner: &'a mut AgentInbox,
}

impl Delivery<'_> {
    pub fn messages(&self) -> &[HistoryMessage] {
        &self
            .owner
            .pending
            .as_ref()
            .expect("claimed delivery")
            .batch
            .messages
    }

    /// Acknowledges delivery only after the history transaction commits. Returns
    /// the acknowledged events for the caller to use in its next model request.
    /// A commit error is returned to the loop, which can retry delivery or pause
    /// to resolve a storage error. The inbox does not retry writes on its own.
    pub fn commit<S: HistoryStore>(self, history: &mut S) -> Result<Vec<HistoryMessage>, S::Error> {
        history.commit(&self.owner.address, self.messages())?;
        let batch = self.owner.pending.take().expect("claimed delivery").batch;
        if let Some(queue) = self.owner.shared.lock().as_mut() {
            queue.release(batch.charge);
        }
        Ok(batch.messages)
    }
}

impl Drop for Delivery<'_> {
    fn drop(&mut self) {
        if let Some(pending) = &mut self.owner.pending {
            pending.attempted_at = Some(Instant::now());
        }
    }
}

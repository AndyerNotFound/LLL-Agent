use std::{
    path::Path,
    sync::{Arc, Condvar, Mutex, MutexGuard, Weak},
    time::{Duration, Instant},
};

use uuid::Uuid;

use crate::{
    AgentAddress, AgentPhase, ApprovalInbox, ApprovalReceiver, ChildInboxFactory, DeliveryFailure,
    DeliveryFailureStage, HistoryMessage, HistoryStore, InboxConfig, InboxError, ToolCallId,
    ToolOutcome, ToolRejection, ToolRequest,
    approval::ApprovalSender,
    model::{MAX_MESSAGES, MAX_PAYLOAD_BYTES},
    pending::PendingDelivery,
    queue::Queue,
    staging::{SpillFile, Submission},
};

struct Shared {
    queue: Mutex<Option<Queue>>,
    changed: Condvar,
    approvals: ApprovalInbox,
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
        // Release the queue guard before closing the independent control
        // channel; queue and approval mailbox locks are never held together.
        self.approvals.close();
        drop(queue);
    }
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
    parent: Option<ApprovalSender>,
}

impl AgentInbox {
    /// Uses the platform's temporary directory for excess payloads.
    pub fn new(address: AgentAddress, config: InboxConfig) -> Result<Self, InboxError> {
        Self::new_in(address, config, std::env::temp_dir())
    }

    /// Uses an existing application-owned directory for temporary spill files.
    /// Use a directory on persistent storage on devices with a RAM-backed temp directory.
    /// Write errors are reported to the sender if a payload needs to spill.
    pub fn new_in(
        address: AgentAddress,
        config: InboxConfig,
        spill_dir: impl AsRef<Path>,
    ) -> Result<Self, InboxError> {
        if !(1..=MAX_MESSAGES).contains(&config.max_messages)
            || !(1..=MAX_PAYLOAD_BYTES).contains(&config.max_payload_bytes)
            || config.max_in_memory_bytes > MAX_PAYLOAD_BYTES
            || !(1..=MAX_PAYLOAD_BYTES).contains(&config.max_tool_output_bytes)
            || config.history_retry_delay.is_zero()
        {
            return Err(InboxError::InvalidConfig);
        }
        Ok(Self {
            address,
            phase: AgentPhase::Idle,
            shared: Arc::new(Shared {
                queue: Mutex::new(Some(Queue::new(config, spill_dir.as_ref().into()))),
                changed: Condvar::new(),
                approvals: ApprovalInbox::with_limits(config),
            }),
            pending: None,
            retry_delay: config.history_retry_delay,
            parent: None,
        })
    }

    pub fn address(&self) -> &AgentAddress {
        &self.address
    }

    /// Receives trusted approval prompts from this agent's direct children.
    /// This control channel remains available in every generation/dispatch phase.
    /// The loop/UI must service it independently of a blocking provider receive.
    pub fn approval_receiver(&self) -> ApprovalReceiver {
        self.shared.approvals.receiver()
    }

    /// Seals this agent as the direct approver of every inbox created by the factory.
    /// The application must assign unique agent IDs within a session.
    pub fn child_factory(&self) -> ChildInboxFactory {
        ChildInboxFactory::new(self.address.clone(), self.shared.approvals.sender())
    }

    pub(crate) fn with_parent(mut self, parent: ApprovalSender) -> Self {
        self.parent = Some(parent);
        self
    }

    pub(crate) fn parent_approval_sender(&self) -> Option<ApprovalSender> {
        self.parent.clone()
    }

    pub(crate) fn argument_budget(&self) -> Result<usize, InboxError> {
        let state = self.shared.lock();
        Ok(state.as_ref().ok_or(InboxError::Closed)?.argument_budget())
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

    /// Returns the failure stage and ordered message IDs of a paused delivery.
    pub fn failed_delivery(&self) -> Option<&DeliveryFailure> {
        if self.shared.lock().is_none() {
            return None;
        }
        self.pending.as_ref()?.failure()
    }

    /// Makes a paused selection immediately eligible with a fresh retry budget.
    /// Returns `false` if delivery is not paused. The original IDs and queue
    /// order are preserved, and the history store is used on the next delivery.
    pub fn retry_failed_delivery(&mut self) -> Result<bool, InboxError> {
        let state = self.shared.lock();
        if state.is_none() {
            drop(state);
            self.pending = None;
            return Err(InboxError::Closed);
        }
        Ok(self
            .pending
            .as_mut()
            .is_some_and(PendingDelivery::retry_failed))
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
    /// a queued terminal result produce a dispatch failure, except jobs owned by
    /// the tool dispatcher: those retain a pending launch decision while awaiting
    /// approval and expire normally if they never start. Workers may continue
    /// running after this point. Service approvals independently while receiving.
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
    /// A selected payload may require a synchronous read from the spill directory.
    /// Returns [`InboxError::DeliveryPaused`] if a selection needs manual recovery.
    pub fn try_receive(&mut self) -> Result<Option<Delivery<'_>>, InboxError> {
        self.claim_delivery(false)
    }

    /// Waits for a ready message, a complete provider batch, or a retry deadline.
    /// Returns [`InboxError::DeliveryPaused`] immediately if retries are exhausted.
    pub fn receive(&mut self) -> Result<Delivery<'_>, InboxError> {
        Ok(self.claim_delivery(true)?.expect("blocking delivery"))
    }

    /// Discards unread messages and their spill files and invalidates senders.
    pub fn close(&mut self) {
        self.shared.close();
        self.pending = None;
    }

    fn claim_delivery(&mut self, wait: bool) -> Result<Option<Delivery<'_>>, InboxError> {
        if !self.prepare_delivery(wait)? {
            return Ok(None);
        }
        let pending = self.pending.as_mut().expect("selected delivery");
        if let Err(error) = pending.batch.load_spills() {
            self.record_delivery_failure(DeliveryFailureStage::SpillRead);
            return Err(error);
        }
        Ok(Some(Delivery {
            owner: self,
            failure_stage: DeliveryFailureStage::Uncommitted,
        }))
    }

    fn record_delivery_failure(&mut self, stage: DeliveryFailureStage) {
        if let Some(pending) = &mut self.pending {
            pending.record_failure(stage, self.retry_delay, Instant::now());
        }
    }

    fn prepare_delivery(&mut self, wait: bool) -> Result<bool, InboxError> {
        let mut state = self.shared.lock();
        loop {
            let Some(queue) = state.as_mut() else {
                drop(state);
                self.pending = None;
                return Err(InboxError::Closed);
            };
            if self.phase != AgentPhase::Idle {
                return Err(InboxError::WrongPhase);
            }
            let now = Instant::now();
            let wait_for = if let Some(pending) = &self.pending {
                let remaining = pending.retry_in(now)?;
                if remaining.is_zero() {
                    return Ok(true);
                }
                Some(remaining)
            } else {
                if let Some(batch) = queue.take_next(now) {
                    self.pending = Some(PendingDelivery::new(batch));
                    return Ok(true);
                }
                queue.next_wait(now)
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
    /// Enqueues the full user input. A spill is written before the ID is returned.
    /// On a capacity or write error the caller still owns the input.
    pub fn send_input(&self, payload: &str) -> Result<Uuid, InboxError> {
        submit(
            &self.shared,
            |queue| queue.submit_user(payload),
            Queue::finish_user_spill,
        )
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

    pub(crate) fn ensure_active(&self) -> Result<(), InboxError> {
        let shared = self.shared.upgrade().ok_or(InboxError::Closed)?;
        let state = shared.lock();
        state
            .as_ref()
            .ok_or(InboxError::Closed)?
            .ensure_active(self.call.uid)
    }

    pub(crate) fn deadline(&self) -> Result<Instant, InboxError> {
        let shared = self.shared.upgrade().ok_or(InboxError::Closed)?;
        let state = shared.lock();
        state
            .as_ref()
            .ok_or(InboxError::Closed)?
            .deadline(self.call.uid)
    }

    pub(crate) fn defer_dispatch(&self) -> Result<(), InboxError> {
        enqueue(&self.shared, |queue| queue.defer_dispatch(self.call.uid))
    }

    /// Admits one handler under the same lock as close and expiry. Closing after
    /// admission does not forcibly stop a handler; it invalidates result delivery.
    pub(crate) fn start(&self) -> Result<(), InboxError> {
        enqueue(&self.shared, |queue| queue.start(self.call.uid))
    }

    pub(crate) fn reject(&self, reason: ToolRejection) -> Result<(), InboxError> {
        enqueue(&self.shared, |queue| queue.reject(self.call.uid, reason))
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

    /// Reports a terminal result. The configured output limit truncates the
    /// UTF-8 text before it is staged. A smaller per-call reservation still
    /// rejects oversize payloads so callers can submit their own shorter result.
    pub fn complete(&self, outcome: ToolOutcome, payload: &str) -> Result<(), InboxError> {
        submit(
            &self.shared,
            |queue| queue.submit_completion(self.call.uid, outcome, payload),
            |queue, token, spill| queue.finish_completion_spill(token, outcome, spill),
        )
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

// Resolve spill I/O between the queue reservation and publication, without the queue lock.
fn submit<'a, T>(
    shared: &Weak<Shared>,
    prepare: impl FnOnce(&mut Queue) -> Result<Submission<'a, T>, InboxError>,
    publish: impl FnOnce(&mut Queue, Uuid, Result<SpillFile, InboxError>) -> Result<T, InboxError>,
) -> Result<T, InboxError> {
    let shared = shared.upgrade().ok_or(InboxError::Closed)?;
    let submission = prepare(shared.lock().as_mut().ok_or(InboxError::Closed)?)?;
    let result = match submission {
        Submission::Ready(value) => Ok(value),
        Submission::Spill {
            token,
            directory,
            text,
        } => {
            let file = SpillFile::write(&directory, text);
            let mut state = shared.lock();
            match state.as_mut() {
                Some(queue) => publish(queue, token, file),
                None => Err(InboxError::Closed),
            }
        }
    };
    shared.changed.notify_one();
    result
}

/// A claimed selection. A failed or dropped delivery remains unread with its
/// original message IDs and consumes one attempt of the selection's retry budget.
#[must_use]
pub struct Delivery<'a> {
    owner: &'a mut AgentInbox,
    failure_stage: DeliveryFailureStage,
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
    /// Returns the original store error on failure. The caller drives each
    /// retry through receive and commit.
    pub fn commit<S: HistoryStore>(
        mut self,
        history: &mut S,
    ) -> Result<Vec<HistoryMessage>, S::Error> {
        self.failure_stage = DeliveryFailureStage::HistoryCommit;
        history.commit(&self.owner.address, self.messages())?;
        let batch = self.owner.pending.take().expect("claimed delivery").batch;
        let (messages, charge) = batch.into_parts();
        if let Some(queue) = self.owner.shared.lock().as_mut() {
            queue.release(charge);
        }
        Ok(messages)
    }
}

impl Drop for Delivery<'_> {
    fn drop(&mut self) {
        self.owner.record_delivery_failure(self.failure_stage);
    }
}

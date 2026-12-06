//! Trusted tool-approval control plane.
//!
//! This module is *not* model text. An [`ApprovalPrompt`] carries an immutable
//! [`ToolCall`] handle and a single-use ticket that only a trusted approver —
//! the direct parent agent or the human user — can redeem exactly once. The
//! call's arguments must never be rendered into the model context through this
//! path, and the `Debug` impls below deliberately omit them.
//!
//! Failure is closed by default:
//!
//! * An expired, closed, cancelled, or already-started call can never be
//!   authorized; [`ToolCall::ensure_active`] is checked before enqueueing,
//!   during every wait, before a decision is returned, and again by
//!   [`ApprovalPrompt::respond`] after it takes the single-use ticket.
//! * A poisoned mailbox lock closes the mailbox instead of continuing on
//!   possibly inconsistent state.
//! * A prompt dropped without an answer disconnects the waiting request, which
//!   yields [`ApprovalDecision::Unavailable`] so the caller can fall back.
//!
//! Mailbox and call queue locks are never held together. A response claims its
//! ticket under the mailbox lock, then verifies the call separately. Handler
//! admission is checked again under the call queue lock. `Shared::close`
//! releases its queue lock before closing the mailbox.

use std::{
    collections::VecDeque,
    fmt,
    sync::{Arc, Condvar, Mutex, MutexGuard, Weak, mpsc},
    time::{Duration, Instant},
};

use uuid::Uuid;

use crate::{
    InboxConfig, InboxError, ToolCall,
    model::{MAX_MESSAGES, MAX_PAYLOAD_BYTES},
};

/// How often a pending request re-checks that its call is still live. Every
/// wait is a bounded `recv_timeout` slice, so cancellation stays prompt
/// without busy-spinning.
const CANCEL_POLL: Duration = Duration::from_millis(25);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApprovalDecision {
    Approve,
    /// Explicit refusal. Final: the dispatcher must not fall back to another
    /// approver and the tool must not run.
    Deny,
    /// This recipient cannot handle the request. For a parent, this routes to the user.
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApprovalRoute {
    Parent,
    User,
    UserFallback,
}

/// The user approval inbox. Keep its owner alive for the session and give a
/// receiver to the trusted user interface. Closing it invalidates all prompts.
pub struct ApprovalInbox {
    shared: Arc<Mailbox>,
}

impl ApprovalInbox {
    pub fn new() -> Self {
        Self::with_limits(InboxConfig::default())
    }

    /// Public constructor for a standalone (root user) approval inbox with
    /// explicit limits. The per-agent inboxes owned by [`crate::AgentInbox`] are
    /// created internally and share its validated configuration.
    pub fn new_with_limits(config: InboxConfig) -> Result<Self, InboxError> {
        if !(1..=MAX_MESSAGES).contains(&config.max_messages)
            || !(1..=MAX_PAYLOAD_BYTES).contains(&config.max_payload_bytes)
        {
            return Err(InboxError::InvalidConfig);
        }
        Ok(Self::with_limits(config))
    }

    /// The caller's configuration was validated when its inbox was created;
    /// clamping here only guards against a future caller that forgot.
    pub(crate) fn with_limits(config: InboxConfig) -> Self {
        Self {
            shared: Arc::new(Mailbox {
                state: Mutex::new(MailboxState {
                    entries: Some(VecDeque::new()),
                    used_bytes: 0,
                }),
                changed: Condvar::new(),
                max_messages: config.max_messages.clamp(1, MAX_MESSAGES),
                max_bytes: config.max_payload_bytes.clamp(1, MAX_PAYLOAD_BYTES),
            }),
        }
    }

    pub fn receiver(&self) -> ApprovalReceiver {
        ApprovalReceiver {
            shared: Arc::downgrade(&self.shared),
        }
    }

    /// Closes the mailbox and wakes every receiver. Each waiting request sees
    /// its decision channel disconnect and yields
    /// [`ApprovalDecision::Unavailable`]; prompts already claimed by an
    /// approver can no longer authorize anything.
    pub fn close(&self) {
        let entries = {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.used_bytes = 0;
            state.entries.take()
        };
        // Release channel senders outside the state lock, then wake receivers.
        drop(entries);
        self.shared.changed.notify_all();
    }

    pub(crate) fn sender(&self) -> ApprovalSender {
        ApprovalSender {
            shared: Arc::downgrade(&self.shared),
        }
    }
}

impl Default for ApprovalInbox {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ApprovalInbox {
    fn drop(&mut self) {
        self.close();
    }
}

impl fmt::Debug for ApprovalInbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalInbox").finish_non_exhaustive()
    }
}

/// Receive prompts from a trusted approval channel, independently of the
/// agent's provider replies and history commits. Each prompt is delivered once.
#[derive(Clone)]
pub struct ApprovalReceiver {
    shared: Weak<Mailbox>,
}

impl ApprovalReceiver {
    pub fn try_receive(&self) -> Result<Option<ApprovalPrompt>, InboxError> {
        self.receive_timeout(Duration::ZERO)
    }

    pub fn receive_timeout(&self, timeout: Duration) -> Result<Option<ApprovalPrompt>, InboxError> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(InboxError::InvalidTimeout)?;
        let shared = self.shared.upgrade().ok_or(InboxError::Closed)?;
        let mut state = shared.lock()?;
        loop {
            prune(&mut state, Instant::now());
            let Some(entries) = state.entries.as_mut() else {
                return Err(InboxError::Closed);
            };
            if let Some(entry) = entries.iter_mut().find(|entry| !entry.claimed) {
                entry.claimed = true;
                return Ok(Some(ApprovalPrompt {
                    shared: self.shared.clone(),
                    ticket: entry.ticket,
                    call: entry.call.clone(),
                    route: entry.route,
                }));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            state = shared
                .changed
                .wait_timeout(state, remaining)
                .map_err(|_| InboxError::Closed)?
                .0;
        }
    }
}

impl fmt::Debug for ApprovalReceiver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalReceiver").finish_non_exhaustive()
    }
}

/// A single-use authority to decide this immutable tool call. Dropping an
/// unanswered prompt signals that the recipient cannot handle it.
#[must_use]
pub struct ApprovalPrompt {
    shared: Weak<Mailbox>,
    ticket: Uuid,
    call: Arc<ToolCall>,
    route: ApprovalRoute,
}

impl ApprovalPrompt {
    pub fn request(&self) -> &ToolCall {
        &self.call
    }

    pub fn route(&self) -> ApprovalRoute {
        self.route
    }

    /// An expired or closed prompt cannot authorize a tool, even if the
    /// request has already been shown to an approver. The ticket is consumed
    /// before the checks, so a decision is sent at most once and only for a
    /// call that is still live at the moment of approval.
    pub fn respond(mut self, decision: ApprovalDecision) -> Result<(), InboxError> {
        let shared = std::mem::take(&mut self.shared)
            .upgrade()
            .ok_or(InboxError::Closed)?;
        let entry = {
            let mut state = shared.lock()?;
            if state.entries.is_none() {
                return Err(InboxError::Closed);
            }
            remove(&mut state, self.ticket).ok_or(InboxError::InactiveCall)?
        };
        // The mailbox lock is released before the call's queue lock is taken.
        if Instant::now() >= entry.deadline {
            return Err(InboxError::InactiveCall);
        }
        entry.call.ensure_active()?;
        entry
            .decision
            .try_send(decision)
            .map_err(|_| InboxError::InactiveCall)
    }
}

impl Drop for ApprovalPrompt {
    fn drop(&mut self) {
        if let Some(shared) = self.shared.upgrade() {
            shared.discard(self.ticket);
        }
    }
}

impl fmt::Debug for ApprovalPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The call's arguments are the approver's secret; never render them.
        f.debug_struct("ApprovalPrompt")
            .field("ticket", &self.ticket)
            .field("route", &self.route)
            .finish()
    }
}

#[derive(Clone)]
pub(crate) struct ApprovalSender {
    shared: Weak<Mailbox>,
}

impl ApprovalSender {
    /// Asks this mailbox to approve the call and blocks until a decision, the
    /// route deadline, or cancellation. The caller passes a deadline already
    /// clamped to the call's own; the mailbox clamps again so no prompt can
    /// outlive the call it would authorize.
    ///
    /// Early cancellation: if the call's inbox closes or the call expires,
    /// the bounded wait notices within [`CANCEL_POLL`] instead of sleeping
    /// out the whole route timeout. A prompt dropped by its approver
    /// disconnects the decision channel and yields
    /// [`ApprovalDecision::Unavailable`] so the caller can fall back.
    pub fn request(
        &self,
        call: &Arc<ToolCall>,
        route: ApprovalRoute,
        deadline: Instant,
    ) -> Result<ApprovalDecision, InboxError> {
        let shared = self.shared.upgrade().ok_or(InboxError::Closed)?;
        // The call must be live before anything is queued.
        call.ensure_active()?;
        let now = Instant::now();
        if deadline <= now {
            return Err(InboxError::InvalidTimeout);
        }
        let deadline = deadline.min(call.deadline()?);
        if deadline <= now {
            return Err(InboxError::InactiveCall);
        }
        let ticket = Uuid::new_v4();
        let (decision, reply) = mpsc::sync_channel(1);
        {
            let mut state = shared.lock()?;
            prune(&mut state, now);
            if state.entries.is_none() {
                return Err(InboxError::Closed);
            }
            // Checked aggregate: a single oversize call or an accounting
            // overflow both fail closed instead of wrapping.
            let used = state
                .used_bytes
                .checked_add(call.argument_bytes())
                .ok_or(InboxError::Full)?;
            let count = state.entries.as_ref().map_or(0, VecDeque::len);
            if count >= shared.max_messages || used > shared.max_bytes {
                return Err(InboxError::Full);
            }
            state.used_bytes = used;
            // `entries` was verified `Some` above and stays so under the lock.
            if let Some(entries) = state.entries.as_mut() {
                entries.push_back(Entry {
                    ticket,
                    call: call.clone(),
                    route,
                    deadline,
                    decision,
                    claimed: false,
                });
            }
        }
        shared.changed.notify_one();
        let mut guard = TicketGuard {
            shared: Arc::downgrade(&shared),
            ticket,
        };
        let decision = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                // Dropping the guard removes the entry and disconnects any
                // prompt that was claimed in the meantime.
                return Err(InboxError::InactiveCall);
            }
            match reply.recv_timeout(remaining.min(CANCEL_POLL)) {
                Ok(decision) => {
                    // A response sent before a scheduler stall must not be
                    // accepted after this route's authority has expired.
                    if Instant::now() >= deadline {
                        return Err(InboxError::InactiveCall);
                    }
                    // Re-validate before handing the decision back: a
                    // cancelled, closed, or expired call must never authorize
                    // the tool, even if an approver answered in time.
                    call.ensure_active()?;
                    guard.defuse();
                    break decision;
                }
                // The prompt expired, was dropped by its approver, or the
                // mailbox closed: the caller falls back.
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    guard.defuse();
                    return Ok(ApprovalDecision::Unavailable);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // Cancellation check: stop early when the call's inbox
                    // closed or the call expired, without the full timeout.
                    call.ensure_active()?;
                }
            }
        };
        Ok(decision)
    }
}

impl fmt::Debug for ApprovalSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalSender").finish_non_exhaustive()
    }
}

struct Mailbox {
    state: Mutex<MailboxState>,
    changed: Condvar,
    max_messages: usize,
    max_bytes: usize,
}

impl Mailbox {
    /// A poisoned lock means an approver panicked mid-decision; fail closed.
    fn lock(&self) -> Result<MutexGuard<'_, MailboxState>, InboxError> {
        self.state.lock().map_err(|_| InboxError::Closed)
    }

    fn discard(&self, ticket: Uuid) {
        if let Ok(mut state) = self.state.lock() {
            remove(&mut state, ticket);
        }
    }
}

struct MailboxState {
    entries: Option<VecDeque<Entry>>,
    /// Aggregate argument bytes of every resident entry, claimed or not. A
    /// claimed prompt keeps its budget until it is answered or dropped.
    used_bytes: usize,
}

struct Entry {
    ticket: Uuid,
    call: Arc<ToolCall>,
    route: ApprovalRoute,
    deadline: Instant,
    decision: mpsc::SyncSender<ApprovalDecision>,
    claimed: bool,
}

/// Drops the ticket's entry on early return or unwind, freeing its budget and
/// disconnecting the decision channel so a late respond cannot authorize.
struct TicketGuard {
    shared: Weak<Mailbox>,
    ticket: Uuid,
}

impl TicketGuard {
    fn defuse(&mut self) {
        self.shared = Weak::new();
    }
}

impl Drop for TicketGuard {
    fn drop(&mut self) {
        if let Some(shared) = self.shared.upgrade() {
            shared.discard(self.ticket);
        }
    }
}

fn prune(state: &mut MailboxState, now: Instant) {
    let Some(entries) = state.entries.as_mut() else {
        return;
    };
    let mut used = state.used_bytes;
    entries.retain(|entry| {
        if entry.deadline > now {
            true
        } else {
            used = used.saturating_sub(entry.call.argument_bytes());
            false
        }
    });
    state.used_bytes = used;
}

fn remove(state: &mut MailboxState, ticket: Uuid) -> Option<Entry> {
    let entries = state.entries.as_mut()?;
    let index = entries.iter().position(|entry| entry.ticket == ticket)?;
    let entry = entries.remove(index)?;
    state.used_bytes = state.used_bytes.saturating_sub(entry.call.argument_bytes());
    Some(entry)
}

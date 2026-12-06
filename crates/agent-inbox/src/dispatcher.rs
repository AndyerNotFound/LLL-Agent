//! Approval routing and execution for a reserved tool batch.
//!
//! [`ToolDispatcher::prepare_batch`] validates the batch, reserves every reply
//! slot atomically, and hands back one [`ToolJob`] per known call. It never
//! asks for an approval and never runs a handler. Unknown tools are rejected
//! before the step ends, without a job and without a prompt.
//!
//! Each job then runs on its own worker thread. A required tool asks the
//! direct parent agent first; anything the parent does short of a decision —
//! unavailable, closed, full, dropped prompt, timeout — falls back to the user,
//! but only while the child call is still live. An explicit denial, from parent
//! or user, is final. The handler executes only after admission (`start`)
//! succeeds, so a handler never runs unapproved, even when approval and expiry
//! race: whoever wins the race decides, and the loser's side effect is a
//! rejection or a queue-reported timeout, never a run.
//!
//! Cancellation never force-stops a handler. Once `start` admits the handler,
//! it runs to completion; a result that arrives after the call's deadline or
//! after the inbox closes fails to deliver and the job reports that error to
//! its caller. The inbox, not the job, turns an unreported expiry into the
//! terminal timeout the provider sees. Dropping a job without running it
//! rejects its call, so a forgotten job can never wedge its batch.

use std::{
    fmt,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    approval::{ApprovalDecision, ApprovalInbox, ApprovalRoute, ApprovalSender},
    inbox::AgentInbox,
    model::{InboxError, ToolOutcome, ToolRejection},
    tool::{ApprovalPolicy, ToolCall, ToolHandler, ToolInvocation, ToolRegistry},
};

/// The fixed inbox result when a handler unwinds. It carries no panic payload.
/// The process's panic hook still runs before catch_unwind; applications must
/// configure any logging/redaction policy at process startup, not by swapping
/// the global hook around concurrent handlers. Abort-mode panics are not caught.
const TOOL_PANIC_RESULT: &str = "tool handler failed without a result";

/// How long each approval route may take. Both budgets are clamped to the
/// original call's deadline: an approval never outlives the call it guards.
#[derive(Clone, Copy, Debug)]
pub struct ApprovalTimeouts {
    /// Maximum wait for the direct parent agent's decision before the job
    /// falls back to the user. Thirty seconds by default: an automated
    /// approver should answer quickly or delegate.
    pub parent: Duration,
    /// Maximum wait for the user's decision. Five minutes by default, long
    /// enough for a human to return to the session.
    pub user: Duration,
}

impl Default for ApprovalTimeouts {
    fn default() -> Self {
        Self {
            parent: Duration::from_secs(30),
            user: Duration::from_secs(300),
        }
    }
}

/// Executes registered tools for one agent's reserved batches. The registry is
/// owned and frozen at construction, the user approval capability is held only
/// weakly, and nothing here runs without a reservation.
pub struct ToolDispatcher {
    registry: ToolRegistry,
    user: ApprovalSender,
    timeouts: ApprovalTimeouts,
}

impl ToolDispatcher {
    /// Freezes the registry and takes a weak capability on the user approval
    /// inbox. Dropping the `ApprovalInbox` fails every later approval closed.
    pub fn new(registry: ToolRegistry, user: &ApprovalInbox, timeouts: ApprovalTimeouts) -> Self {
        Self {
            registry,
            user: user.sender(),
            timeouts,
        }
    }

    /// Validates and reserves the whole batch, then returns one job per known
    /// call. Unknown tools are rejected immediately (their provider reply is
    /// queued before `finish_step`) and produce no job and no approval prompt.
    ///
    /// Pre-reservation checks fail with no reservation at all: unusable timeout
    /// settings yield [`InboxError::InvalidTimeout`], and aggregated argument
    /// bytes above the inbox budget yield [`InboxError::Full`]. Names are
    /// checked after the reservation, because rejecting an unknown tool needs
    /// the reserved reply sender — an unregistered (or invalid) name therefore
    /// surfaces as an unknown-tool rejection, not as a pre-reservation error.
    ///
    /// An empty slice fails with [`InboxError::EmptyBatch`], like any batch.
    pub fn prepare_batch(
        &self,
        inbox: &mut AgentInbox,
        calls: &[ToolInvocation<'_>],
    ) -> Result<Vec<ToolJob>, InboxError> {
        self.check_timeouts()?;
        let budget = inbox.argument_budget()?;
        let total_arguments = calls.iter().try_fold(0usize, |total, call| {
            total
                .checked_add(call.arguments.len())
                .ok_or(InboxError::Full)
        })?;
        if total_arguments > budget {
            return Err(InboxError::Full);
        }

        let requests: Vec<_> = calls.iter().map(|call| call.request).collect();
        let senders = inbox.begin_tool_batch(&requests)?;
        let parent = inbox.parent_approval_sender();
        let requester = inbox.address().clone();

        let mut jobs = Vec::with_capacity(senders.len());
        for (sender, invocation) in senders.into_iter().zip(calls) {
            // Snapshot handler existence before the job is created; the frozen
            // registry cannot change underneath a running batch.
            let Some((policy, handler)) = self.registry.get(invocation.name) else {
                sender.reject(ToolRejection::UnknownTool)?;
                continue;
            };
            // The dispatcher owns this call's terminal event from here until
            // the job runs or is dropped, so `finish_step` must not emit a
            // dispatch failure for it.
            sender.defer_dispatch()?;
            jobs.push(ToolJob::new(
                Arc::new(ToolCall::assemble(
                    sender,
                    requester.clone(),
                    invocation.name,
                    Arc::clone(&invocation.arguments),
                )),
                handler,
                policy,
                parent.clone(),
                self.user.clone(),
                self.timeouts,
            ));
        }
        Ok(jobs)
    }

    fn check_timeouts(&self) -> Result<(), InboxError> {
        if self.timeouts.parent.is_zero() || self.timeouts.user.is_zero() {
            return Err(InboxError::InvalidTimeout);
        }
        let now = Instant::now();
        now.checked_add(self.timeouts.parent)
            .ok_or(InboxError::InvalidTimeout)?;
        now.checked_add(self.timeouts.user)
            .ok_or(InboxError::InvalidTimeout)?;
        Ok(())
    }
}

impl fmt::Debug for ToolDispatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolDispatcher")
            .field("registry", &self.registry)
            .field("timeouts", &self.timeouts)
            .finish_non_exhaustive()
    }
}

/// One runnable tool call. Running it consumes the job; dropping it without
/// running rejects the call as [`ToolRejection::ApprovalUnavailable`], so a
/// forgotten job fails closed instead of wedging its batch. A job that cannot
/// start (expired call, closed inbox) reports the inbox error instead and
/// leaves the terminal event to the queue.
#[must_use = "an unrun job rejects its call; run it or drop it deliberately"]
pub struct ToolJob {
    inner: Option<Job>,
}

impl fmt::Debug for ToolJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolJob")
            .field("call", &self.inner.as_ref().map(|job| &job.call))
            .finish_non_exhaustive()
    }
}

struct Job {
    call: Arc<ToolCall>,
    handler: ToolHandler,
    policy: ApprovalPolicy,
    parent: Option<ApprovalSender>,
    user: ApprovalSender,
    timeouts: ApprovalTimeouts,
}

impl ToolJob {
    pub(crate) fn new(
        call: Arc<ToolCall>,
        handler: ToolHandler,
        policy: ApprovalPolicy,
        parent: Option<ApprovalSender>,
        user: ApprovalSender,
        timeouts: ApprovalTimeouts,
    ) -> Self {
        Self {
            inner: Some(Job {
                call,
                handler,
                policy,
                parent,
                user,
                timeouts,
            }),
        }
    }

    /// Approves and runs this call on the worker thread. Returns `Ok(())` when
    /// a terminal event was reported — including a denial, an unavailable
    /// approval, a handler error, and a panic. Returns `Err` only when the call
    /// can no longer produce a terminal event at all (expired, closed, or a
    /// failed delivery), leaving the queue to time the call out.
    pub fn run(mut self) -> Result<(), InboxError> {
        let job = self.inner.take().expect("a job runs at most once");
        job.execute()
    }
}

impl Drop for ToolJob {
    fn drop(&mut self) {
        if let Some(job) = self.inner.take() {
            // Fail closed: an unrun call must not linger as dispatchable. The
            // queue rejects this only while the call is unstarted and live, so
            // a started or expired call can never receive a duplicate terminal
            // event here.
            let _ = job.call.reject(ToolRejection::ApprovalUnavailable);
        }
    }
}

/// What the approval gate decided.
enum Verdict {
    /// Approval obtained; run the handler.
    Proceed,
    /// Explicit denial; the job reports `ApprovalDenied` and never runs.
    Denied,
    /// A terminal `ApprovalUnavailable` rejection was already reported.
    Unavailable,
}

impl Job {
    fn execute(self) -> Result<(), InboxError> {
        let Job {
            call,
            handler,
            policy,
            parent,
            user,
            timeouts,
        } = self;
        // Fail before asking: an expired, closed, started, or completed call
        // has no terminal event left to win, and the queue reports its timeout.
        call.ensure_active()?;
        if policy == ApprovalPolicy::Required {
            match approve(&call, parent.as_ref(), &user, timeouts)? {
                Verdict::Proceed => {}
                Verdict::Denied => return call.reject(ToolRejection::ApprovalDenied),
                Verdict::Unavailable => return Ok(()),
            }
        }
        // Admission is the single atomic hand-off from "awaiting approval" to
        // "running". After it succeeds the handler runs to completion; the job
        // never force-stops it, and the queue will not emit a second terminal
        // event for the call.
        call.start()?;
        let (outcome, payload) = match catch_unwind(AssertUnwindSafe(|| handler(&call))) {
            Ok(Ok(result)) => (ToolOutcome::Succeeded, result),
            Ok(Err(message)) => (ToolOutcome::Failed, message),
            Err(_) => (ToolOutcome::Failed, TOOL_PANIC_RESULT.to_owned()),
        };
        deliver_result(&call, outcome, &payload)
    }
}

/// Delivers the handler's result. An oversized result is downgraded to a short
/// failed one so the batch can always drain; the handler is never rerun, and
/// other delivery errors (expiry, closed inbox, spill failure) surface to the
/// caller instead of being retried here.
fn deliver_result(call: &ToolCall, outcome: ToolOutcome, payload: &str) -> Result<(), InboxError> {
    match call.complete(outcome, payload) {
        Ok(()) => Ok(()),
        Err(InboxError::PayloadTooLarge) => call.complete(ToolOutcome::Failed, ""),
        Err(error) => Err(error),
    }
}

/// Drives one required tool through the approval gate.
fn approve(
    call: &Arc<ToolCall>,
    parent: Option<&ApprovalSender>,
    user: &ApprovalSender,
    timeouts: ApprovalTimeouts,
) -> Result<Verdict, InboxError> {
    // Ask the direct parent first. A denial is final; anything else the parent
    // does — unavailable, closed, full, dropped prompt, timeout — falls back.
    if let Some(parent) = parent {
        let deadline = clamp_deadline(call.deadline()?, timeouts.parent);
        match parent.request(call, ApprovalRoute::Parent, deadline) {
            Ok(ApprovalDecision::Approve) => return Ok(Verdict::Proceed),
            Ok(ApprovalDecision::Deny) => return Ok(Verdict::Denied),
            Ok(ApprovalDecision::Unavailable) | Err(_) => {}
        }
    }
    // Fall back only while the call is still live: an expired call has no
    // approval left to win, and the queue reports its terminal timeout.
    call.ensure_active()?;
    let route = if parent.is_some() {
        ApprovalRoute::UserFallback
    } else {
        ApprovalRoute::User
    };
    let deadline = clamp_deadline(call.deadline()?, timeouts.user);
    match user.request(call, route, deadline) {
        Ok(ApprovalDecision::Approve) => Ok(Verdict::Proceed),
        Ok(ApprovalDecision::Deny) => Ok(Verdict::Denied),
        // The user could not decide either. If the call itself has since
        // expired or the inbox closed, surface that error so the receiver can
        // time the call out; otherwise reject the call closed.
        Ok(ApprovalDecision::Unavailable) | Err(_) => {
            call.ensure_active()?;
            call.reject(ToolRejection::ApprovalUnavailable)?;
            Ok(Verdict::Unavailable)
        }
    }
}

/// An approval route may take at most its budget, and never more than the
/// guarded call has left.
fn clamp_deadline(call_deadline: Instant, budget: Duration) -> Instant {
    Instant::now()
        .checked_add(budget)
        .unwrap_or(call_deadline)
        .min(call_deadline)
}

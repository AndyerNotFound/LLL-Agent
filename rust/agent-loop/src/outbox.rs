//! Ordered admission for approved work.
//!
//! Every model-driven tool call travels the same path: the network adapter parses a
//! reply, the [`crate::harness::Harness`] classifies it, the tool layer resolves
//! approval, and only then does the call reach this module. The outbox is the last
//! checkpoint before a body runs, so concurrency is decided in exactly one place.
//!
//! Two lanes exist, and they are independent:
//!
//! * [`OutboxLane::Tool`] bounds tool bodies. `max_tool_parallelism` caps the lane and
//!   an optional per-tool cap bounds one tool name (see
//!   [`crate::AgentConfig::tool_parallel_limits`]).
//! * [`OutboxLane::SubAgent`] bounds dispatched sub-agent rounds, so
//!   `max_subagent_parallelism` limits *runs*, not merely dispatch records.
//! * [`OutboxLane::Compaction`] bounds context compaction. Its capacity is one, so a
//!   second compaction request waits instead of summarizing the same transcript twice,
//!   and it never takes capacity that a tool body needs.
//!
//! Properties that matter here:
//!
//! * **Queue instead of fail.** A call that arrives at a saturated lane waits in the
//!   outbox. It is not rejected, and no other lane is blocked while it waits.
//! * **One order.** Waiters are granted by `(priority, ticket)`: a higher priority runs
//!   first, equal priority is strictly first-in-first-out. A waiter blocked by its own
//!   per-tool cap is skipped rather than blocking the foreign tool behind it, so one
//!   busy name cannot close the lane.
//! * **Bypass is explicit.** Privileged commands (`kill`, `exit`, `clear`) and
//!   coordination tools that wait on another agent return
//!   [`crate::tool::Tool::outbox_policy`] as [`OutboxPolicy::Bypass`]. They never wait,
//!   never consume a permit, and are counted as bypasses for observability.
//! * **Nested work reuses its outer permit.** A tool body that calls back into the tool
//!   layer, or a child that dispatches a grandchild, must not queue behind the permit it
//!   already owns. The innermost call inherits the permit through a per-lane
//!   thread-local depth, mirroring the inline nested batches in [`crate::tool_loop`].
//! * **Waiting is bounded.** Every wait honours the caller's
//!   [`CancellationToken`], so a deadline or an abort drains the queue entry instead of
//!   parking a worker forever.
//!
//! Acquisition happens *after* approval and *after* foreground/background routing, so a
//! call waiting on a human never holds capacity that another call needs.

use crate::tool::CancellationToken;
use serde::Serialize;
use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How often a parked waiter re-checks cancellation. Grants use the condvar, so this
/// only bounds how long an abort takes to become visible.
const WAIT_POLL: Duration = Duration::from_millis(20);

/// Number of lanes; also the width of the per-thread nesting counter.
const LANES: usize = 3;

thread_local! {
    /// Permits currently held by this thread, per lane. Used only to decide whether a
    /// submission must reuse an outer permit instead of queueing behind it.
    static HELD: Cell<[u16; LANES]> = const { Cell::new([0; LANES]) };
}

/// Take a hold on `lane` for this thread.
fn enter(lane: OutboxLane) {
    HELD.with(|held| {
        let mut counts = held.get();
        let index = lane.index();
        counts[index] = counts[index].saturating_add(1);
        held.set(counts);
    });
}

fn leave(lane: OutboxLane) {
    HELD.with(|held| {
        let mut counts = held.get();
        let index = lane.index();
        counts[index] = counts[index].saturating_sub(1);
        held.set(counts);
    });
}

/// Whether this thread already runs under an outbox permit for `lane`.
///
/// Dispatch uses this to hand a child the permit its caller already owns: a parent that
/// waits for the child it just dispatched must not hold the only permit the child needs.
pub fn permits_held_here(lane: OutboxLane) -> bool {
    HELD.with(|held| held.get()[lane.index()] > 0)
}

/// One independent concurrency lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OutboxLane {
    /// Tool bodies, shared by the root agent and every managed child.
    Tool,
    /// Dispatched sub-agent rounds, held for the whole run.
    SubAgent,
    /// One context compaction, held for the whole summarization request.
    Compaction,
}

impl OutboxLane {
    pub const ALL: [Self; LANES] = [Self::Tool, Self::SubAgent, Self::Compaction];

    const fn index(self) -> usize {
        match self {
            Self::Tool => 0,
            Self::SubAgent => 1,
            Self::Compaction => 2,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::SubAgent => "subagent",
            Self::Compaction => "compaction",
        }
    }
}

/// Ordering class inside one lane. Higher runs first; equal priority is FIFO.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OutboxPriority {
    Low = 0,
    #[default]
    Normal = 1,
    High = 2,
}

impl OutboxPriority {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
        }
    }
}

/// One unit of work offered to a lane.
#[derive(Clone, Debug)]
pub struct OutboxRequest {
    pub lane: OutboxLane,
    /// Tool name for [`OutboxLane::Tool`], stable agent uid for [`OutboxLane::SubAgent`].
    /// Also the key of the per-tool cap.
    pub name: String,
    pub session_id: String,
    pub agent_id: String,
    pub priority: OutboxPriority,
}

impl OutboxRequest {
    pub fn new(lane: OutboxLane, name: impl Into<String>) -> Self {
        Self {
            lane,
            name: name.into(),
            session_id: String::new(),
            agent_id: String::new(),
            priority: OutboxPriority::Normal,
        }
    }

    pub fn tool(name: impl Into<String>) -> Self {
        Self::new(OutboxLane::Tool, name)
    }

    pub fn subagent(name: impl Into<String>) -> Self {
        Self::new(OutboxLane::SubAgent, name)
    }

    pub fn compaction(name: impl Into<String>) -> Self {
        Self::new(OutboxLane::Compaction, name)
    }

    pub fn with_owner(
        mut self,
        session_id: impl Into<String>,
        agent_id: impl Into<String>,
    ) -> Self {
        self.session_id = session_id.into();
        self.agent_id = agent_id.into();
        self
    }

    pub fn with_priority(mut self, priority: OutboxPriority) -> Self {
        self.priority = priority;
        self
    }
}

/// Lane and per-tool capacity. A per-tool value of zero means "no per-tool bound".
#[derive(Clone, Debug)]
pub struct OutboxLimits {
    pub tool: usize,
    pub subagent: usize,
    /// Compaction capacity. One is the useful value: a second pass over the same
    /// transcript would only duplicate the first.
    pub compaction: usize,
    pub per_tool: BTreeMap<String, usize>,
}

impl Default for OutboxLimits {
    fn default() -> Self {
        Self {
            tool: 4,
            subagent: 2,
            compaction: 1,
            per_tool: BTreeMap::new(),
        }
    }
}

impl OutboxLimits {
    fn per_tool_limit(&self, name: &str) -> Option<usize> {
        self.per_tool.get(name).copied().filter(|limit| *limit > 0)
    }
}

/// Whether one tool run joins a lane or bypasses admission entirely.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutboxPolicy {
    /// Join the tool lane, queueing when it is saturated. This is the normal path.
    #[default]
    Queue,
    /// Never join the lane.
    ///
    /// Coordination tools (which wait for another agent to finish) and privileged
    /// commands (kill / exit / clear) must run immediately: waiting for a permit the
    /// work they wait on also needs would deadlock the narrowest budgets.
    Bypass,
}

/// How a background task is admitted to its lane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutboxAdmission {
    /// The worker waits in the lane until a permit is free.
    #[default]
    Queue,
    /// Refuse the dispatch when the lane is already full at dispatch time. Control-plane
    /// commands use this so a status reply never parks behind the work it inspects.
    Try,
}

/// How a background worker is admitted to a lane.
#[derive(Clone, Debug)]
pub(crate) enum WorkerAdmission {
    /// The worker waits in the lane for the whole body.
    Queue(OutboxRequest),
    /// The worker already runs under its dispatcher's permit. Acquiring a second one
    /// would deadlock a parent that waits for the child it just dispatched.
    Inherited,
}

impl WorkerAdmission {
    pub(crate) fn acquire(
        &self,
        outbox: &Outbox,
        cancellation: &CancellationToken,
    ) -> Result<Option<OutboxPermit>, OutboxError> {
        match self {
            Self::Queue(request) => outbox.submit(request.clone(), cancellation).map(Some),
            Self::Inherited => Ok(None),
        }
    }
}

/// Why a submission never ran. Both variants end the call instead of running it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutboxError {
    /// The inherited deadline expired while queued.
    TimedOut,
    /// The caller was cancelled while queued.
    Cancelled,
}

impl OutboxError {
    pub fn message(self, name: &str) -> String {
        match self {
            Self::TimedOut => {
                format!("{name}: timed out while queued in the outbox; cancellation requested")
            }
            Self::Cancelled => format!("{name}: cancelled while queued in the outbox"),
        }
    }
}

/// Bounds every lane of one runtime. Cloneable; all clones share the same scheduler, so
/// the root agent and every managed child draw from the same pool.
#[derive(Clone)]
pub struct Outbox {
    inner: Arc<Inner>,
}

struct Inner {
    limits: OutboxLimits,
    state: Mutex<State>,
    wake: Condvar,
}

#[derive(Default)]
struct State {
    running: BTreeMap<OutboxLane, usize>,
    running_by_name: BTreeMap<String, usize>,
    /// Waiters in grant order. Always kept sorted by `(priority, ticket)`.
    queue: Vec<Queued>,
    next_ticket: u64,
    stats: OutboxStats,
}

struct Queued {
    ticket: u64,
    request: OutboxRequest,
    admission: Arc<Admission>,
    since: Instant,
}

impl Queued {
    /// Sort key: highest priority first, then oldest ticket first.
    fn order(&self) -> (Reverse<OutboxPriority>, u64) {
        (Reverse(self.request.priority), self.ticket)
    }
}

/// True when a waiter in `request`'s lane would be granted before a request that has
/// not entered the queue yet. Equal priority is FIFO, so any equal-priority waiter
/// already queued has precedence; so does a higher-priority one.
fn has_precedence(state: &State, request: &OutboxRequest) -> bool {
    state.queue.iter().any(|queued| {
        queued.request.lane == request.lane && queued.request.priority >= request.priority
    })
}

/// Handshake between a parked waiter and the scheduler. The scheduler reserves the
/// capacity *before* publishing the grant, so a slow waiter can never lose its slot.
#[derive(Default)]
struct Admission(AtomicU8);

impl Admission {
    const WAITING: u8 = 0;
    const GRANTED: u8 = 1;
    const ABANDONED: u8 = 2;
    /// A reserved ticket that its owner has not claimed yet. The scheduler skips it, so
    /// it holds its place in the queue without running or consuming capacity.
    const DEFERRED: u8 = 3;

    /// Turn a reservation into an ordinary waiter. False when it was already abandoned.
    fn claim(&self) -> bool {
        self.0
            .compare_exchange(
                Self::DEFERRED,
                Self::WAITING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    fn deferred(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::DEFERRED
    }

    /// Publish a fresh ticket as reserved, before it enters the queue.
    fn defer(&self) {
        let _ = self.0.compare_exchange(
            Self::WAITING,
            Self::DEFERRED,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    fn grant(&self) -> bool {
        self.0
            .compare_exchange(
                Self::WAITING,
                Self::GRANTED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    fn granted(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::GRANTED
    }

    /// Retire a ticket that has not been granted, whether it was waiting or reserved.
    fn abandon(&self) -> bool {
        self.0
            .compare_exchange(
                Self::WAITING,
                Self::ABANDONED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .or_else(|_| {
                self.0.compare_exchange(
                    Self::DEFERRED,
                    Self::ABANDONED,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
            })
            .is_ok()
    }
}

/// Counters for hosts that watch admission pressure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct OutboxStats {
    pub admitted: u64,
    pub queued: u64,
    pub bypassed: u64,
    pub completed: u64,
    pub cancelled: u64,
    pub timed_out: u64,
    pub peak_queue: usize,
    pub longest_wait_millis: u64,
}

/// One waiter, in grant order.
#[derive(Clone, Debug, Serialize)]
pub struct OutboxQueueEntry {
    pub ticket: u64,
    pub lane: &'static str,
    pub name: String,
    pub session_id: String,
    pub agent_id: String,
    pub priority: &'static str,
    pub waited_millis: u64,
}

/// Point-in-time view of the scheduler, exposed through the daemon status reply.
#[derive(Clone, Debug, Serialize)]
pub struct OutboxSnapshot {
    pub tool_limit: usize,
    pub tool_running: usize,
    pub tool_queued: usize,
    pub subagent_limit: usize,
    pub subagent_running: usize,
    pub subagent_queued: usize,
    pub compaction_limit: usize,
    pub compaction_running: usize,
    pub compaction_queued: usize,
    pub queue: Vec<OutboxQueueEntry>,
    pub stats: OutboxStats,
}

impl Outbox {
    /// Build a scheduler. A zero lane limit is treated as one, matching the execution
    /// pools, which never have zero threads.
    pub fn with_limits(limits: OutboxLimits) -> Self {
        Self {
            inner: Arc::new(Inner {
                limits: OutboxLimits {
                    tool: limits.tool.max(1),
                    subagent: limits.subagent.max(1),
                    compaction: limits.compaction.max(1),
                    per_tool: limits.per_tool,
                },
                state: Mutex::new(State::default()),
                wake: Condvar::new(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn lane_limit(&self, lane: OutboxLane) -> usize {
        match lane {
            OutboxLane::Tool => self.inner.limits.tool,
            OutboxLane::SubAgent => self.inner.limits.subagent,
            OutboxLane::Compaction => self.inner.limits.compaction,
        }
    }

    /// Free permits in `lane` right now.
    pub fn available(&self, lane: OutboxLane) -> usize {
        let running = self.lock().running.get(&lane).copied().unwrap_or(0);
        self.lane_limit(lane).saturating_sub(running)
    }

    /// Bodies running in `lane` right now.
    pub fn running(&self, lane: OutboxLane) -> usize {
        self.lock().running.get(&lane).copied().unwrap_or(0)
    }

    /// Waiters parked in `lane` right now.
    pub fn queued(&self, lane: OutboxLane) -> usize {
        self.lock()
            .queue
            .iter()
            .filter(|queued| queued.request.lane == lane)
            .count()
    }

    /// Whether `request` could start without waiting. Advisory: a control-plane command
    /// uses this to refuse instead of queueing. The real admission is [`Self::submit`].
    pub fn admits(&self, request: &OutboxRequest) -> bool {
        let state = self.lock();
        !has_precedence(&state, request) && self.fits(&state, request)
    }

    /// Run `request` without joining a lane.
    ///
    /// Privileged commands and coordination tools use this: they must never wait behind
    /// queued work, and they must not consume capacity that real work needs.
    pub fn bypass(&self, request: OutboxRequest) -> OutboxPermit {
        {
            let mut state = self.lock();
            state.stats.bypassed = state.stats.bypassed.saturating_add(1);
        }
        OutboxPermit::from_bypass(request.lane, request.name)
    }

    /// Admit `request`, queueing when its lane or its per-tool cap is saturated.
    ///
    /// The returned permit owns the capacity until it is dropped, also when the body
    /// panics. A nested submission on a thread that already holds this lane returns a
    /// permit that reuses the outer one and never waits.
    pub fn submit(
        &self,
        request: OutboxRequest,
        cancellation: &CancellationToken,
    ) -> Result<OutboxPermit, OutboxError> {
        if permits_held_here(request.lane) {
            enter(request.lane);
            return Ok(OutboxPermit::nested(request.lane));
        }
        if cancellation.is_cancelled() {
            return Err(rejection(cancellation));
        }
        let (ticket, admission, since) = {
            let mut state = self.lock();
            let ticket = state.next_ticket;
            state.next_ticket = ticket.saturating_add(1);
            if !has_precedence(&state, &request) && self.fits(&state, &request) {
                self.account_start(&mut state, request.lane, &request.name);
                drop(state);
                enter(request.lane);
                return Ok(OutboxPermit::admitted(
                    self.clone(),
                    request.lane,
                    request.name,
                    ticket,
                    Duration::ZERO,
                ));
            }
            let admission = Arc::new(Admission::default());
            let since = Instant::now();
            let entry = Queued {
                ticket,
                request: request.clone(),
                admission: admission.clone(),
                since,
            };
            let order = (Reverse(request.priority), ticket);
            let position = state
                .queue
                .iter()
                .position(|queued| queued.request.lane == request.lane && queued.order() > order)
                .unwrap_or(state.queue.len());
            state.queue.insert(position, entry);
            state.stats.queued = state.stats.queued.saturating_add(1);
            state.stats.peak_queue = state.stats.peak_queue.max(state.queue.len());
            self.dispatch(&mut state);
            drop(state);
            self.inner.wake.notify_all();
            (ticket, admission, since)
        };
        self.wait(request, ticket, admission, since, cancellation)
    }

    /// Take a place in the queue without running or consuming capacity.
    ///
    /// The reservation holds a ticket in `(priority, ticket)` order but the scheduler
    /// skips it until [`OutboxReservation::claim`] is called, so nothing runs on its
    /// behalf while its owner decides. Work submitted afterwards may still be admitted:
    /// a reservation that is never claimed must not close its lane.
    ///
    /// Compaction uses this. The decision to compact is made when a reply reports a
    /// prompt size over its model's threshold; the summarization itself must wait for the
    /// foreground tool batch that reply asked for to finish.
    pub fn reserve(&self, request: OutboxRequest) -> OutboxReservation {
        let since = Instant::now();
        let (ticket, admission) = {
            let mut state = self.lock();
            let ticket = state.next_ticket;
            state.next_ticket = ticket.saturating_add(1);
            let admission = Arc::new(Admission::default());
            // Publish the reservation before it enters the queue, so the scheduler can
            // never grant it between the insert and the state change.
            admission.defer();
            let entry = Queued {
                ticket,
                request: request.clone(),
                admission: admission.clone(),
                since,
            };
            let order = (Reverse(request.priority), ticket);
            let position = state
                .queue
                .iter()
                .position(|queued| queued.request.lane == request.lane && queued.order() > order)
                .unwrap_or(state.queue.len());
            state.queue.insert(position, entry);
            state.stats.queued = state.stats.queued.saturating_add(1);
            state.stats.peak_queue = state.stats.peak_queue.max(state.queue.len());
            (ticket, admission)
        };
        OutboxReservation {
            outbox: self.clone(),
            request,
            ticket,
            admission,
            since,
            claimed: false,
        }
    }

    /// Park until this ticket is granted, is cancelled, or its deadline expires.
    fn wait(
        &self,
        request: OutboxRequest,
        ticket: u64,
        admission: Arc<Admission>,
        since: Instant,
        cancellation: &CancellationToken,
    ) -> Result<OutboxPermit, OutboxError> {
        loop {
            if admission.granted() {
                let waited = since.elapsed();
                let waited_millis = waited.as_millis() as u64;
                {
                    let mut state = self.lock();
                    if waited_millis > state.stats.longest_wait_millis {
                        state.stats.longest_wait_millis = waited_millis;
                    }
                }
                enter(request.lane);
                let permit = OutboxPermit::admitted(
                    self.clone(),
                    request.lane,
                    request.name,
                    ticket,
                    waited,
                );
                // A deadline that lands between the grant and this check must not start
                // the body; dropping the permit hands the slot to the next waiter.
                if cancellation.is_cancelled() {
                    drop(permit);
                    return Err(rejection(cancellation));
                }
                return Ok(permit);
            }
            if cancellation.is_cancelled() {
                let reason = rejection(cancellation);
                if admission.abandon() {
                    let mut state = self.lock();
                    if let Some(position) = state
                        .queue
                        .iter()
                        .position(|queued| queued.ticket == ticket)
                    {
                        state.queue.remove(position);
                    }
                    match reason {
                        OutboxError::TimedOut => {
                            state.stats.timed_out = state.stats.timed_out.saturating_add(1);
                        }
                        OutboxError::Cancelled => {
                            state.stats.cancelled = state.stats.cancelled.saturating_add(1);
                        }
                    }
                    drop(state);
                    self.inner.wake.notify_all();
                    return Err(reason);
                }
                // The scheduler granted this ticket between the check and the abandon;
                // the permit is real, so take it instead of leaking a slot.
                continue;
            }
            let state = self.lock();
            if admission.granted() {
                drop(state);
                continue;
            }
            let (state, _) = self
                .inner
                .wake
                .wait_timeout(state, WAIT_POLL)
                .unwrap_or_else(|error| error.into_inner());
            drop(state);
        }
    }

    /// Grant every waiter that fits, in `(priority, ticket)` order.
    ///
    /// Capacity is reserved here, before the waiter wakes, so a grant cannot be lost.
    /// A waiter blocked by its own per-tool cap is skipped: the next tool may still run.
    fn dispatch(&self, state: &mut State) {
        let mut index = 0;
        while index < state.queue.len() {
            // A reserved ticket never runs and never consumes capacity before its owner
            // claims it. Other requests may still be admitted while it waits, so a
            // reservation that is never claimed cannot close its lane.
            if state.queue[index].admission.deferred()
                || !self.fits(state, &state.queue[index].request)
            {
                index += 1;
                continue;
            }
            let entry = state.queue.remove(index);
            if !entry.admission.grant() {
                // Cancelled at the same instant; the waiter already removed itself.
                continue;
            }
            self.account_start(state, entry.request.lane, &entry.request.name);
            // `remove` shifted the next waiter into `index`; do not advance.
        }
    }

    fn fits(&self, state: &State, request: &OutboxRequest) -> bool {
        let running = state.running.get(&request.lane).copied().unwrap_or(0);
        if running >= self.lane_limit(request.lane) {
            return false;
        }
        let per_tool = if request.lane == OutboxLane::Tool {
            self.inner.limits.per_tool_limit(&request.name)
        } else {
            None
        };
        if let Some(limit) = per_tool {
            let running = state
                .running_by_name
                .get(&request.name)
                .copied()
                .unwrap_or(0);
            if running >= limit {
                return false;
            }
        }
        true
    }

    fn account_start(&self, state: &mut State, lane: OutboxLane, name: &str) {
        *state.running.entry(lane).or_insert(0) += 1;
        if lane == OutboxLane::Tool {
            *state.running_by_name.entry(name.to_owned()).or_insert(0) += 1;
        }
        state.stats.admitted = state.stats.admitted.saturating_add(1);
    }

    fn release(&self, lane: OutboxLane, name: &str) {
        let mut state = self.lock();
        if let Some(running) = state.running.get_mut(&lane) {
            *running = running.saturating_sub(1);
        }
        // Only the tool lane is counted per name; a sub-agent uid must never decrement a
        // tool that happens to share the string.
        let per_tool = if lane == OutboxLane::Tool {
            state.running_by_name.get_mut(name)
        } else {
            None
        };
        if let Some(running) = per_tool {
            *running = running.saturating_sub(1);
        }
        state.stats.completed = state.stats.completed.saturating_add(1);
        self.dispatch(&mut state);
        drop(state);
        self.inner.wake.notify_all();
    }

    /// Point-in-time state, including the queue in grant order.
    pub fn snapshot(&self) -> OutboxSnapshot {
        let state = self.lock();
        let count = |lane| {
            state
                .queue
                .iter()
                .filter(|queued| queued.request.lane == lane)
                .count()
        };
        OutboxSnapshot {
            tool_limit: self.inner.limits.tool,
            tool_running: state.running.get(&OutboxLane::Tool).copied().unwrap_or(0),
            tool_queued: count(OutboxLane::Tool),
            subagent_limit: self.inner.limits.subagent,
            subagent_running: state
                .running
                .get(&OutboxLane::SubAgent)
                .copied()
                .unwrap_or(0),
            subagent_queued: count(OutboxLane::SubAgent),
            compaction_limit: self.inner.limits.compaction,
            compaction_running: state
                .running
                .get(&OutboxLane::Compaction)
                .copied()
                .unwrap_or(0),
            compaction_queued: count(OutboxLane::Compaction),
            queue: state
                .queue
                .iter()
                .map(|queued| OutboxQueueEntry {
                    ticket: queued.ticket,
                    lane: queued.request.lane.as_str(),
                    name: queued.request.name.clone(),
                    session_id: queued.request.session_id.clone(),
                    agent_id: queued.request.agent_id.clone(),
                    priority: queued.request.priority.as_str(),
                    waited_millis: queued.since.elapsed().as_millis() as u64,
                })
                .collect(),
            stats: state.stats,
        }
    }
}

fn rejection(cancellation: &CancellationToken) -> OutboxError {
    if cancellation.is_timed_out() {
        OutboxError::TimedOut
    } else {
        OutboxError::Cancelled
    }
}

/// A queued place that has not claimed its turn yet.
///
/// A reservation holds a `(priority, ticket)` position but is skipped by the scheduler
/// until [`OutboxReservation::claim`] is called. Dropping an unclaimed reservation
/// withdraws it, so a decision that is never acted on cannot strand the lane.
pub struct OutboxReservation {
    outbox: Outbox,
    request: OutboxRequest,
    ticket: u64,
    admission: Arc<Admission>,
    since: Instant,
    claimed: bool,
}

impl OutboxReservation {
    /// Admission order this reservation holds.
    pub fn ticket(&self) -> u64 {
        self.ticket
    }

    /// How long the reservation has been waiting.
    pub fn waited(&self) -> Duration {
        self.since.elapsed()
    }

    /// Join the queue for real and block until the permit is granted.
    ///
    /// Claiming is one-way: afterwards the reservation behaves exactly like a request
    /// submitted at its original ticket.
    pub fn claim(mut self, cancellation: &CancellationToken) -> Result<OutboxPermit, OutboxError> {
        self.claimed = true;
        if !self.admission.claim() {
            // Already withdrawn: nothing to claim, and nothing left in the queue.
            return Err(rejection(cancellation));
        }
        {
            let mut state = self.outbox.lock();
            self.outbox.dispatch(&mut state);
            drop(state);
            self.outbox.inner.wake.notify_all();
        }
        self.outbox.wait(
            self.request.clone(),
            self.ticket,
            self.admission.clone(),
            self.since,
            cancellation,
        )
    }

    /// Withdraw the reservation. Returns false when it had already been claimed.
    pub fn withdraw(mut self) -> bool {
        if self.claimed {
            return false;
        }
        let withdrawn = self.admission.abandon();
        self.claimed = true;
        self.remove_from_queue();
        withdrawn
    }

    fn remove_from_queue(&self) {
        let mut state = self.outbox.lock();
        if let Some(position) = state
            .queue
            .iter()
            .position(|queued| queued.ticket == self.ticket)
        {
            state.queue.remove(position);
        }
        drop(state);
        self.outbox.inner.wake.notify_all();
    }
}

impl Drop for OutboxReservation {
    fn drop(&mut self) {
        // A claimed reservation has left the queue through `dispatch` and releases its
        // capacity through the permit it returned. Anything else still occupies a slot,
        // so it is removed here: a decision that is never acted on must not strand it.
        if self.claimed {
            return;
        }
        self.admission.abandon();
        self.remove_from_queue();
    }
}

/// Capacity held for one admitted body. Dropping it returns the permit and wakes the
/// next waiter, including on unwind.
pub struct OutboxPermit {
    /// `Some` only for a permit that owns real capacity.
    outbox: Option<Outbox>,
    lane: OutboxLane,
    name: String,
    ticket: u64,
    waited: Duration,
    /// False for a bypass, which must not raise the thread's hold count.
    counted: bool,
    /// The thread-local depth is only correct on the thread that acquired the permit.
    _thread_bound: PhantomData<*const ()>,
}

impl OutboxPermit {
    fn admitted(
        outbox: Outbox,
        lane: OutboxLane,
        name: String,
        ticket: u64,
        waited: Duration,
    ) -> Self {
        Self {
            outbox: Some(outbox),
            lane,
            name,
            ticket,
            waited,
            counted: true,
            _thread_bound: PhantomData,
        }
    }

    fn nested(lane: OutboxLane) -> Self {
        Self {
            outbox: None,
            lane,
            name: String::new(),
            ticket: 0,
            waited: Duration::ZERO,
            counted: true,
            _thread_bound: PhantomData,
        }
    }

    fn from_bypass(lane: OutboxLane, name: String) -> Self {
        Self {
            outbox: None,
            lane,
            name,
            ticket: 0,
            waited: Duration::ZERO,
            counted: false,
            _thread_bound: PhantomData,
        }
    }

    /// Admission order inside its lane.
    pub fn ticket(&self) -> u64 {
        self.ticket
    }

    /// How long the request waited in the outbox.
    pub fn waited(&self) -> Duration {
        self.waited
    }

    /// True for a privileged command that skipped admission.
    pub fn bypassed(&self) -> bool {
        !self.counted
    }
}

impl Drop for OutboxPermit {
    fn drop(&mut self) {
        if self.counted {
            leave(self.lane);
        }
        if let Some(outbox) = self.outbox.take() {
            outbox.release(self.lane, &self.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    const WAIT: Duration = Duration::from_secs(5);

    fn wait_until(mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if ready() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("condition was not met before the deadline");
    }

    fn single_tool() -> Outbox {
        Outbox::with_limits(OutboxLimits {
            tool: 1,
            subagent: 1,
            compaction: 1,
            per_tool: BTreeMap::new(),
        })
    }

    fn admit(outbox: &Outbox, name: &str) -> OutboxPermit {
        outbox
            .submit(OutboxRequest::tool(name), &CancellationToken::default())
            .expect("an idle lane must admit")
    }

    fn queued_request(outbox: &Outbox, request: OutboxRequest) -> std::thread::JoinHandle<()> {
        let outbox = outbox.clone();
        std::thread::spawn(move || {
            let _permit = outbox
                .submit(request, &CancellationToken::default())
                .expect("queued admission");
        })
    }

    /// Hold one permit on a helper thread so the test thread's nesting depth stays zero.
    fn hold_elsewhere(
        outbox: &Outbox,
        request: OutboxRequest,
    ) -> (std::thread::JoinHandle<()>, mpsc::Sender<()>) {
        let (ready_tx, ready_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        let outbox = outbox.clone();
        let holder = std::thread::spawn(move || {
            let _permit = outbox
                .submit(request, &CancellationToken::default())
                .expect("holder admission");
            let _ = ready_tx.send(());
            let _ = gate_rx.recv_timeout(Duration::from_secs(5));
        });
        ready_rx.recv_timeout(WAIT).expect("holder started");
        (holder, gate_tx)
    }

    #[test]
    fn an_idle_lane_admits_without_a_queue_entry() {
        let outbox = single_tool();
        let permit = admit(&outbox, "echo");
        assert!(!permit.bypassed());
        assert_eq!(permit.ticket(), 0);
        assert_eq!(permit.waited(), Duration::ZERO);
        let snapshot = outbox.snapshot();
        assert_eq!(snapshot.tool_running, 1);
        assert_eq!(snapshot.tool_queued, 0);
        assert_eq!(snapshot.stats.admitted, 1);
        drop(permit);
        assert_eq!(outbox.available(OutboxLane::Tool), 1);
        assert_eq!(outbox.snapshot().stats.completed, 1);
    }

    #[test]
    fn queued_calls_start_in_submission_order() {
        let outbox = single_tool();
        let order = Arc::new(Mutex::new(Vec::new()));
        let first = admit(&outbox, "first");
        let mut handles = Vec::new();
        for index in 0..3 {
            let name = format!("call-{index}");
            let handle = {
                let outbox = outbox.clone();
                let order = order.clone();
                let name = name.clone();
                std::thread::spawn(move || {
                    let _permit = outbox
                        .submit(
                            OutboxRequest::tool(name.clone()),
                            &CancellationToken::default(),
                        )
                        .expect("queued admission");
                    order.lock().expect("order").push(name);
                })
            };
            // Wait for each waiter to be parked before submitting the next one, so
            // ticket order is deterministic instead of racing thread start-up.
            let queued = index + 1;
            wait_until(|| outbox.snapshot().tool_queued == queued);
            handles.push(handle);
        }
        let snapshot = outbox.snapshot();
        assert_eq!(
            snapshot
                .queue
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["call-0", "call-1", "call-2"]
        );
        assert_eq!(snapshot.stats.peak_queue, 3);
        drop(first);
        for handle in handles {
            handle.join().expect("waiter thread");
        }
        assert_eq!(
            order.lock().expect("order").as_slice(),
            ["call-0", "call-1", "call-2"]
        );
    }

    #[test]
    fn a_per_tool_limit_holds_only_that_tool_name() {
        let mut per_tool = BTreeMap::new();
        per_tool.insert("heavy".to_string(), 1usize);
        let outbox = Outbox::with_limits(OutboxLimits {
            tool: 4,
            subagent: 1,
            compaction: 1,
            per_tool,
        });
        let (holder, gate) = hold_elsewhere(&outbox, OutboxRequest::tool("heavy"));
        let waiting = queued_request(&outbox, OutboxRequest::tool("heavy"));
        wait_until(|| outbox.snapshot().tool_queued == 1);
        // A different tool still fits: the capped waiter must not close the lane.
        let light = admit(&outbox, "light");
        let snapshot = outbox.snapshot();
        assert_eq!(snapshot.tool_running, 2);
        assert_eq!(snapshot.tool_queued, 1);
        gate.send(()).expect("release the permit");
        holder.join().expect("holder thread");
        waiting.join().expect("waiter thread");
        drop(light);
        assert_eq!(outbox.available(OutboxLane::Tool), 4);
    }

    #[test]
    fn a_high_priority_request_overtakes_queued_normal_work() {
        let outbox = single_tool();
        let order = Arc::new(Mutex::new(Vec::new()));
        let held = admit(&outbox, "held");
        let normal = {
            let outbox = outbox.clone();
            let order = order.clone();
            std::thread::spawn(move || {
                let _permit = outbox
                    .submit(OutboxRequest::tool("normal"), &CancellationToken::default())
                    .expect("queued admission");
                order.lock().expect("order").push("normal");
            })
        };
        wait_until(|| outbox.snapshot().tool_queued == 1);
        let urgent = {
            let outbox = outbox.clone();
            let order = order.clone();
            std::thread::spawn(move || {
                let _permit = outbox
                    .submit(
                        OutboxRequest::tool("urgent").with_priority(OutboxPriority::High),
                        &CancellationToken::default(),
                    )
                    .expect("queued admission");
                order.lock().expect("order").push("urgent");
            })
        };
        wait_until(|| outbox.snapshot().tool_queued == 2);
        assert_eq!(outbox.snapshot().queue[0].name, "urgent");
        drop(held);
        normal.join().expect("normal waiter");
        urgent.join().expect("urgent waiter");
        assert_eq!(
            order.lock().expect("order").as_slice(),
            ["urgent", "normal"]
        );
    }

    #[test]
    fn cancellation_drains_a_queued_entry_without_consuming_capacity() {
        let outbox = single_tool();
        let held = admit(&outbox, "held");
        let token = CancellationToken::default();
        let waiter = {
            let outbox = outbox.clone();
            let token = token.clone();
            std::thread::spawn(move || outbox.submit(OutboxRequest::tool("waiting"), &token).err())
        };
        wait_until(|| outbox.snapshot().tool_queued == 1);
        token.cancel();
        assert_eq!(
            waiter.join().expect("waiter thread"),
            Some(OutboxError::Cancelled)
        );
        let snapshot = outbox.snapshot();
        assert_eq!(snapshot.tool_queued, 0);
        assert_eq!(snapshot.stats.cancelled, 1);
        drop(held);
        assert_eq!(outbox.available(OutboxLane::Tool), 1);
    }

    #[test]
    fn a_timeout_reports_while_the_permit_stays_with_its_owner() {
        let outbox = single_tool();
        let (holder, gate) = hold_elsewhere(&outbox, OutboxRequest::tool("held"));
        let expiring = CancellationToken::default().with_timeout(Duration::from_millis(30));
        assert_eq!(
            outbox
                .submit(OutboxRequest::tool("waiting"), &expiring)
                .err(),
            Some(OutboxError::TimedOut)
        );
        assert_eq!(outbox.snapshot().stats.timed_out, 1);
        assert_eq!(outbox.available(OutboxLane::Tool), 0);
        gate.send(()).expect("release the permit");
        holder.join().expect("holder thread");
        assert_eq!(outbox.available(OutboxLane::Tool), 1);
    }

    #[test]
    fn nested_submission_reuses_the_thread_permit() {
        let outbox = single_tool();
        let outer = admit(&outbox, "outer");
        let inner = outbox
            .submit(OutboxRequest::tool("inner"), &CancellationToken::default())
            .expect("a nested body must not wait for its own permit");
        let snapshot = outbox.snapshot();
        assert_eq!(snapshot.tool_running, 1, "both bodies share one permit");
        assert_eq!(snapshot.tool_queued, 0);
        assert!(permits_held_here(OutboxLane::Tool));
        drop(inner);
        assert!(permits_held_here(OutboxLane::Tool));
        drop(outer);
        assert!(!permits_held_here(OutboxLane::Tool));
        assert_eq!(outbox.available(OutboxLane::Tool), 1);
    }

    #[test]
    fn a_bypass_runs_while_the_lane_is_saturated() {
        let outbox = single_tool();
        let (holder, gate) = hold_elsewhere(&outbox, OutboxRequest::tool("held"));
        let permit = outbox.bypass(OutboxRequest::tool("kill"));
        assert!(permit.bypassed());
        assert_eq!(permit.ticket(), 0);
        assert_eq!(outbox.snapshot().stats.bypassed, 1);
        assert_eq!(outbox.available(OutboxLane::Tool), 0);
        // A bypass must not raise the thread's hold count: nested work still queues.
        assert!(!permits_held_here(OutboxLane::Tool));
        drop(permit);
        assert_eq!(outbox.snapshot().stats.completed, 0);
        gate.send(()).expect("release the permit");
        holder.join().expect("holder thread");
    }

    #[test]
    fn a_panicking_body_returns_its_permit() {
        let outbox = single_tool();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _permit = admit(&outbox, "boom");
            panic!("tool body exploded");
        }));
        assert!(result.is_err());
        assert_eq!(outbox.available(OutboxLane::Tool), 1);
        assert_eq!(outbox.snapshot().stats.completed, 1);
    }

    #[test]
    fn a_reservation_holds_its_place_without_running() {
        let outbox = single_tool();
        let held = admit(&outbox, "held");
        let reservation = outbox.reserve(OutboxRequest::tool("later"));
        let snapshot = outbox.snapshot();
        assert_eq!(snapshot.tool_queued, 1);
        assert_eq!(snapshot.tool_running, 1);
        assert_eq!(snapshot.stats.admitted, 1, "a reservation runs nothing");

        let order = Arc::new(Mutex::new(Vec::new()));
        let overtaker = {
            let outbox = outbox.clone();
            let order = order.clone();
            std::thread::spawn(move || {
                let _permit = outbox
                    .submit(
                        OutboxRequest::tool("overtaker"),
                        &CancellationToken::default(),
                    )
                    .expect("queued admission");
                order.lock().expect("order").push("overtaker");
            })
        };
        wait_until(|| outbox.snapshot().tool_queued == 2);
        // The reserved ticket holds the earlier ticket, so the queue lists it first.
        assert_eq!(
            outbox
                .snapshot()
                .queue
                .iter()
                .map(|entry| entry.name.clone())
                .collect::<Vec<_>>(),
            ["later", "overtaker"]
        );

        drop(held);
        // The lane is free, but the reserved ticket is skipped: the later request is
        // admitted instead of waiting for a decision that has not been made yet.
        overtaker.join().expect("overtaker thread");
        assert_eq!(order.lock().expect("order").as_slice(), ["overtaker"]);
        assert_eq!(outbox.snapshot().queue[0].name, "later");
        assert_eq!(outbox.snapshot().stats.admitted, 2);

        let permit = reservation
            .claim(&CancellationToken::default())
            .expect("a claimed reservation runs");
        assert_eq!(outbox.snapshot().stats.admitted, 3);
        drop(permit);
        assert_eq!(outbox.available(OutboxLane::Tool), 1);
    }

    #[test]
    fn withdrawing_a_reservation_frees_the_queue() {
        let outbox = single_tool();
        let held = admit(&outbox, "held");
        let reservation = outbox.reserve(OutboxRequest::tool("dropped"));
        assert_eq!(outbox.snapshot().tool_queued, 1);
        assert!(reservation.withdraw());
        assert_eq!(outbox.snapshot().tool_queued, 0);
        drop(held);
        assert_eq!(outbox.available(OutboxLane::Tool), 1);
        assert_eq!(outbox.snapshot().stats.admitted, 1);
    }

    #[test]
    fn a_dropped_reservation_never_strands_the_lane() {
        let outbox = single_tool();
        {
            let _reservation = outbox.reserve(OutboxRequest::tool("forgotten"));
        }
        assert_eq!(outbox.snapshot().tool_queued, 0);
        let permit = admit(&outbox, "next");
        assert_eq!(outbox.snapshot().tool_running, 1);
        drop(permit);
    }

    #[test]
    fn the_compaction_lane_is_independent_of_tools_and_agents() {
        let outbox = single_tool();
        let tool = admit(&outbox, "echo");
        let child = outbox
            .submit(
                OutboxRequest::subagent("sub-1"),
                &CancellationToken::default(),
            )
            .expect("an idle sub-agent lane must admit");
        // The tool lane is full, yet compaction has its own capacity.
        let compaction = outbox
            .submit(
                OutboxRequest::compaction("session:agent"),
                &CancellationToken::default(),
            )
            .expect("compaction must not wait behind a tool body");
        let snapshot = outbox.snapshot();
        assert_eq!(snapshot.compaction_limit, 1);
        assert_eq!(snapshot.compaction_running, 1);
        assert_eq!(snapshot.tool_running, 1);
        assert_eq!(snapshot.subagent_running, 1);
        // A second compaction queues: one pass over a transcript is enough.
        let waiting = queued_request(&outbox, OutboxRequest::compaction("other"));
        wait_until(|| outbox.snapshot().compaction_queued == 1);
        assert_eq!(outbox.snapshot().queue[0].lane, "compaction");
        drop(compaction);
        waiting.join().expect("waiter thread");
        drop(child);
        drop(tool);
        assert_eq!(outbox.available(OutboxLane::Compaction), 1);
    }

    #[test]
    fn lanes_are_bounded_and_ordered_independently() {
        let outbox = single_tool();
        let tool = admit(&outbox, "echo");
        let child = outbox
            .submit(
                OutboxRequest::subagent("sub-1"),
                &CancellationToken::default(),
            )
            .expect("an idle sub-agent lane must admit");
        let snapshot = outbox.snapshot();
        assert_eq!(snapshot.tool_running, 1);
        assert_eq!(snapshot.subagent_running, 1);
        assert_eq!(snapshot.subagent_limit, 1);
        let waiting = queued_request(&outbox, OutboxRequest::subagent("sub-2"));
        wait_until(|| outbox.snapshot().subagent_queued == 1);
        assert_eq!(
            outbox.snapshot().queue[0].lane,
            "subagent",
            "the tool lane stays free while the sub-agent lane queues"
        );
        drop(child);
        waiting.join().expect("waiter thread");
        drop(tool);
        assert_eq!(outbox.available(OutboxLane::SubAgent), 1);
    }

    #[test]
    fn an_advisory_probe_reports_a_full_lane() {
        let outbox = single_tool();
        let request = OutboxRequest::tool("echo");
        assert!(outbox.admits(&request));
        let held = admit(&outbox, "echo");
        assert!(!outbox.admits(&request));
        drop(held);
        assert!(outbox.admits(&request));
    }

    #[test]
    fn a_snapshot_reports_owner_identity_and_queue_depth() {
        let outbox = single_tool();
        let held = admit(&outbox, "held");
        let token = CancellationToken::default();
        let waiter = {
            let outbox = outbox.clone();
            let token = token.clone();
            std::thread::spawn(move || {
                outbox
                    .submit(
                        OutboxRequest::tool("sleep")
                            .with_owner("session", "agent")
                            .with_priority(OutboxPriority::Low),
                        &token,
                    )
                    .err()
            })
        };
        wait_until(|| outbox.snapshot().tool_queued == 1);
        let mut snapshot = outbox.snapshot();
        let entry = snapshot.queue.remove(0);
        assert_eq!(entry.lane, "tool");
        assert_eq!(entry.name, "sleep");
        assert_eq!(entry.session_id, "session");
        assert_eq!(entry.agent_id, "agent");
        assert_eq!(entry.priority, "low");
        token.cancel();
        assert_eq!(
            waiter.join().expect("waiter thread"),
            Some(OutboxError::Cancelled)
        );
        drop(held);
    }

    #[test]
    fn a_granted_ticket_is_never_leaked_when_cancellation_races() {
        let outbox = single_tool();
        let held = admit(&outbox, "held");
        let token = CancellationToken::default();
        let waiter = {
            let outbox = outbox.clone();
            let token = token.clone();
            std::thread::spawn(move || {
                // Either the grant wins (the permit is released on drop) or the
                // cancellation wins (an error); neither may leak the lane.
                let _ = outbox.submit(OutboxRequest::tool("racy"), &token);
            })
        };
        wait_until(|| outbox.snapshot().tool_queued == 1);
        drop(held);
        token.cancel();
        waiter.join().expect("waiter thread");
        wait_until(|| outbox.available(OutboxLane::Tool) == 1);
        assert_eq!(outbox.snapshot().stats.queued, 1);
    }

    #[test]
    fn concurrent_waiters_never_exceed_the_lane_limit() {
        let outbox = Outbox::with_limits(OutboxLimits {
            tool: 2,
            subagent: 1,
            compaction: 1,
            per_tool: BTreeMap::new(),
        });
        let running = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let completed = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..6 {
            let outbox = outbox.clone();
            let running = running.clone();
            let peak = peak.clone();
            let completed = completed.clone();
            handles.push(std::thread::spawn(move || {
                let _permit = outbox
                    .submit(OutboxRequest::tool("echo"), &CancellationToken::default())
                    .expect("queued admission");
                let now = running.fetch_add(1, Ordering::AcqRel) + 1;
                peak.fetch_max(now, Ordering::AcqRel);
                std::thread::sleep(Duration::from_millis(5));
                running.fetch_sub(1, Ordering::AcqRel);
                completed.fetch_add(1, Ordering::AcqRel);
            }));
        }
        for handle in handles {
            handle.join().expect("waiter thread");
        }
        assert_eq!(peak.load(Ordering::Acquire), 2);
        assert_eq!(completed.load(Ordering::Acquire), 6);
        let stats = outbox.snapshot().stats;
        assert_eq!(stats.admitted, 6);
        assert_eq!(stats.completed, 6);
        assert_eq!(outbox.available(OutboxLane::Tool), 2);
    }
}

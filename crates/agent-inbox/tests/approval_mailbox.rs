//! Mailbox-focused approval tests: close, timeout, wake, and capacity bounds.
//!
//! These complement `tool_approval.rs` (routing and dispatcher integration).
//! They assume the same dispatcher contract: `ToolDispatcher::new(registry,
//! user, ApprovalTimeouts)`, `AgentInbox::approval_receiver`, and
//! `child_factory().create(agent_id, config)`. Every wait is bounded so a
//! wedged mailbox fails the test instead of hanging it.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use agent_inbox::{
    AgentAddress, AgentInbox, ApprovalDecision, ApprovalInbox, ApprovalPolicy, ApprovalPrompt,
    ApprovalReceiver, ApprovalRoute, ApprovalTimeouts, HistoryMessage, HistoryStore, InboxConfig,
    InboxError, MessageKind, ReplyStatus, ToolDispatcher, ToolInvocation, ToolJob, ToolMode,
    ToolOutcome, ToolRegistry, ToolRejection, ToolRequest,
};

const WAIT: Duration = Duration::from_secs(5);
/// Generous bound for an operation that must finish long before `WAIT`.
const PROMPT_BOUND: Duration = Duration::from_secs(2);
const SHORT: Duration = Duration::from_millis(50);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const REPLY_BYTES: usize = 64;
const ARGS: &str = "{\"path\":\"/tmp/out\"}";

type Calls = Arc<AtomicUsize>;

struct MemoryHistory;

impl HistoryStore for MemoryHistory {
    type Error = ();

    fn commit(&mut self, _: &AgentAddress, _: &[HistoryMessage]) -> Result<(), ()> {
        Ok(())
    }
}

struct Agent {
    inbox: AgentInbox,
}

impl Agent {
    fn root(config: InboxConfig) -> Self {
        let address = AgentAddress::new("session", "root").unwrap();
        Self {
            inbox: AgentInbox::new(address, config).unwrap(),
        }
    }

    fn child(parent: &Agent, agent_id: &str, config: InboxConfig) -> Self {
        Self {
            inbox: parent
                .inbox
                .child_factory()
                .create(agent_id, config)
                .unwrap(),
        }
    }

    fn dispatch(
        &mut self,
        dispatcher: &ToolDispatcher,
        calls: &[ToolInvocation<'_>],
    ) -> Vec<ToolJob> {
        let jobs = dispatcher.prepare_batch(&mut self.inbox, calls).unwrap();
        self.inbox.finish_step().unwrap();
        jobs
    }

    fn receive(&mut self) -> Vec<HistoryMessage> {
        self.inbox
            .try_receive()
            .unwrap()
            .expect("delivery")
            .commit(&mut MemoryHistory)
            .unwrap()
    }

    fn nothing_left(&mut self) {
        assert!(
            self.inbox.try_receive().unwrap().is_none(),
            "extra delivery"
        );
    }

    fn finish(&mut self, expected: &[(&str, ReplyStatus)]) {
        assert_eq!(replies(&self.receive()), expected);
        self.nothing_left();
    }
}

fn setup() -> (ApprovalInbox, Calls, ToolRegistry) {
    let calls: Calls = Arc::new(AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    for (name, policy) in [
        ("echo", ApprovalPolicy::NotRequired),
        ("write", ApprovalPolicy::Required),
    ] {
        let recorded = Arc::clone(&calls);
        registry
            .register(name, policy, move |call| {
                recorded.fetch_add(1, Ordering::SeqCst);
                Ok(format!("ran {}", call.name()))
            })
            .unwrap();
    }
    (ApprovalInbox::new(), calls, registry)
}

fn write<'a>(id: &'a str, args: &'a str) -> ToolInvocation<'a> {
    ToolInvocation {
        request: ToolRequest {
            provider_call_id: id,
            mode: ToolMode::Blocking {
                reply_bytes: REPLY_BYTES,
            },
            timeout: CALL_TIMEOUT,
        },
        name: "write",
        arguments: Arc::from(args),
    }
}

fn launch(jobs: Vec<ToolJob>) -> Vec<thread::JoinHandle<()>> {
    jobs.into_iter()
        .map(|job| thread::spawn(move || job.run().unwrap()))
        .collect()
}

fn join(handles: Vec<thread::JoinHandle<()>>) {
    for handle in handles {
        handle.join().unwrap();
    }
}

/// Runs a job on a thread and reports the result through a channel so the
/// test can bound how long the run took.
fn run_reported(job: ToolJob) -> mpsc::Receiver<Result<(), InboxError>> {
    let (sent, received) = mpsc::channel();
    thread::spawn(move || {
        let _ = sent.send(job.run());
    });
    received
}

fn recv(receiver: &ApprovalReceiver) -> ApprovalPrompt {
    receiver
        .receive_timeout(WAIT)
        .unwrap()
        .expect("approval prompt")
}

fn succeeded(call: &str) -> (&str, ReplyStatus) {
    (call, ReplyStatus::Completed(ToolOutcome::Succeeded))
}

fn rejected(call: &str, rejection: ToolRejection) -> (&str, ReplyStatus) {
    (call, ReplyStatus::Rejected(rejection))
}

fn replies(messages: &[HistoryMessage]) -> Vec<(&str, ReplyStatus)> {
    messages
        .iter()
        .filter_map(|message| match &message.kind {
            MessageKind::ToolReply { call, status } => Some((&*call.provider_id, *status)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_closed_approval_inbox_fails_a_blocked_receiver_promptly() {
    let user = ApprovalInbox::new();
    let approvals = user.receiver();
    let blocked = thread::spawn(move || approvals.receive_timeout(WAIT));
    thread::sleep(SHORT);

    let started = Instant::now();
    user.close();
    let result = blocked.join().unwrap();
    assert!(
        started.elapsed() < PROMPT_BOUND,
        "close must wake a blocked receiver instead of letting it wait out {:?}",
        WAIT
    );
    assert!(matches!(result, Err(InboxError::Closed)), "{result:?}");
}

#[test]
fn a_receiver_timeout_is_none_and_a_new_prompt_wakes_it_promptly() {
    let (user, _calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root(InboxConfig::default());
    let approvals = user.receiver();

    let started = Instant::now();
    assert!(approvals.receive_timeout(SHORT).unwrap().is_none());
    assert!(
        started.elapsed() >= SHORT,
        "the receiver timeout must actually wait"
    );
    assert!(approvals.try_receive().unwrap().is_none());

    // A prompt enqueued while a receiver is blocked wakes it at once.
    let waiter = thread::spawn(move || approvals.receive_timeout(WAIT));
    root.inbox.begin_generation().unwrap();
    let handles = launch(root.dispatch(&dispatcher, &[write("call-write", ARGS)]));
    let started = Instant::now();
    let prompt = waiter.join().unwrap().unwrap().expect("prompt");
    assert!(
        started.elapsed() < PROMPT_BOUND,
        "enqueue must wake the waiting receiver"
    );
    assert_eq!(prompt.route(), ApprovalRoute::User);
    prompt.respond(ApprovalDecision::Approve).unwrap();
    join(handles);
    root.finish(&[succeeded("call-write")]);
}

/// A claimed prompt keeps its budget slot until it is answered, so a sibling
/// cannot squeeze in, and answering releases the slot again.
#[test]
fn a_claimed_prompt_holds_its_slot_until_it_is_answered() {
    let config = InboxConfig {
        max_messages: 1,
        ..InboxConfig::default()
    };
    let (user, _calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let root = Agent::root(InboxConfig::default());
    let parent = Agent::child(&root, "parent", config);
    let parent_approvals = parent.inbox.approval_receiver();
    let mut sibling = Agent::child(&parent, "sibling", InboxConfig::default());
    let mut leaf = Agent::child(&parent, "leaf", InboxConfig::default());

    sibling.inbox.begin_generation().unwrap();
    let sibling_handles = launch(sibling.dispatch(&dispatcher, &[write("call-sibling", ARGS)]));
    // Holding the claimed prompt is what keeps the only slot taken.
    let held = recv(&parent_approvals);

    leaf.inbox.begin_generation().unwrap();
    let handles = launch(leaf.dispatch(&dispatcher, &[write("call-write", ARGS)]));
    let prompt = recv(&user.receiver());
    assert_eq!(prompt.route(), ApprovalRoute::UserFallback);
    prompt.respond(ApprovalDecision::Approve).unwrap();
    join(handles);
    leaf.finish(&[succeeded("call-write")]);

    held.respond(ApprovalDecision::Approve).unwrap();
    join(sibling_handles);
    sibling.finish(&[succeeded("call-sibling")]);
    assert!(parent_approvals.try_receive().unwrap().is_none());
}

#[test]
fn a_prompt_dropped_by_its_approver_falls_back_to_the_user() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let root = Agent::root(InboxConfig::default());
    let parent = Agent::child(&root, "parent", InboxConfig::default());
    let mut leaf = Agent::child(&parent, "leaf", InboxConfig::default());
    let parent_approvals = parent.inbox.approval_receiver();

    leaf.inbox.begin_generation().unwrap();
    let handles = launch(leaf.dispatch(&dispatcher, &[write("call-write", ARGS)]));
    // Dropping without an answer disconnects the waiting request.
    drop(recv(&parent_approvals));

    let prompt = recv(&user.receiver());
    assert_eq!(prompt.route(), ApprovalRoute::UserFallback);
    assert_eq!(prompt.request().requester().agent_id(), "leaf");
    prompt.respond(ApprovalDecision::Approve).unwrap();
    join(handles);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    leaf.finish(&[succeeded("call-write")]);
}

/// The call expires while the user still holds its prompt: the request must
/// end at the call deadline instead of sleeping out the whole user timeout,
/// and the stale prompt can no longer authorize anything.
#[test]
fn a_request_ends_at_its_call_deadline_instead_of_the_full_user_timeout() {
    let (user, calls, registry) = setup();
    let timeouts = ApprovalTimeouts {
        parent: WAIT,
        user: WAIT,
    };
    let dispatcher = ToolDispatcher::new(registry, &user, timeouts);
    let mut root = Agent::root(InboxConfig::default());
    let approvals = user.receiver();

    root.inbox.begin_generation().unwrap();
    let soon = ToolInvocation {
        request: ToolRequest {
            provider_call_id: "call-soon",
            mode: ToolMode::Blocking {
                reply_bytes: REPLY_BYTES,
            },
            timeout: SHORT,
        },
        name: "write",
        arguments: Arc::from(ARGS),
    };
    let mut jobs = root.dispatch(&dispatcher, &[soon]);
    let result = run_reported(jobs.pop().unwrap());
    let prompt = recv(&approvals);
    assert_eq!(prompt.route(), ApprovalRoute::User);

    thread::sleep(Duration::from_millis(150));
    let outcome = result
        .recv_timeout(PROMPT_BOUND)
        .expect("the request must be cancelled by the call deadline, long before the user timeout");
    assert!(
        outcome.is_ok() || outcome == Err(InboxError::InactiveCall),
        "{outcome:?}"
    );

    let late = prompt.respond(ApprovalDecision::Approve).unwrap_err();
    assert_eq!(late, InboxError::InactiveCall);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "an expired call never runs"
    );

    // The call still reaches a terminal reply; it neither ran nor stayed pending.
    let messages = root.receive();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(matches!(
        &messages[0].kind,
        MessageKind::ToolReply { status, .. }
            if !matches!(status, ReplyStatus::Completed(ToolOutcome::Succeeded) | ReplyStatus::Dispatched)
    ));
    root.nothing_left();
}

#[test]
fn a_closed_user_inbox_ends_a_pending_request_promptly() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root(InboxConfig::default());
    let approvals = user.receiver();

    root.inbox.begin_generation().unwrap();
    let handles = launch(root.dispatch(&dispatcher, &[write("call-write", ARGS)]));
    let prompt = recv(&approvals);

    // Hold the prompt across the close, so the request is cancelled by the
    // closing itself and not by a dropped prompt.
    let started = Instant::now();
    user.close();
    join(handles);
    assert!(
        started.elapsed() < PROMPT_BOUND,
        "closing the user inbox must cancel the pending request instead of waiting out {WAIT:?}"
    );
    let late = prompt.respond(ApprovalDecision::Approve).unwrap_err();
    assert_eq!(late, InboxError::Closed);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "a closed approval channel fails closed"
    );
    root.finish(&[rejected("call-write", ToolRejection::ApprovalUnavailable)]);
}

//! Approval routing: `prepare_batch` reserves and returns, `finish_step` reopens
//! delivery, and each job then drives its own approval and execution.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use agent_inbox::{
    AgentAddress, AgentInbox, AgentPhase, ApprovalDecision, ApprovalInbox, ApprovalPolicy,
    ApprovalPrompt, ApprovalReceiver, ApprovalRoute, ApprovalTimeouts, HistoryMessage,
    HistoryStore, InboxConfig, InboxError, MessageKind, ReplyStatus, SqliteHistory, ToolDispatcher,
    ToolInvocation, ToolJob, ToolMode, ToolOutcome, ToolRegistry, ToolRejection, ToolRequest,
};

/// Every wait is bounded so a wedged dispatcher fails the test instead of hanging it.
const WAIT: Duration = Duration::from_secs(5);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const REPLY_BYTES: usize = 64;
/// Tool arguments for every call; longer than the smallest approval budget here.
const ARGS: &str = "{\"path\":\"/tmp/out\"}";

type Calls = Arc<AtomicUsize>;

/// A store for the tests that never read history back.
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
        let inbox = AgentInbox::new(address, config).unwrap();
        Self { inbox }
    }

    fn child(parent: &Agent, agent_id: &str, config: InboxConfig) -> Self {
        let inbox = parent
            .inbox
            .child_factory()
            .create(agent_id, config)
            .unwrap();
        Self { inbox }
    }

    /// Reserves the batch, reopens delivery at once, and hands back the jobs.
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
        let delivery = self.inbox.try_receive().unwrap().expect("delivery");
        delivery.commit(&mut MemoryHistory).unwrap()
    }

    fn nothing_left(&mut self) {
        assert!(
            self.inbox.try_receive().unwrap().is_none(),
            "extra delivery"
        );
    }

    fn finish(&mut self, expected: &[(&str, ReplyStatus)]) {
        assert_eq!(replies(&self.receive()), expected, "provider replies");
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
    blocking(id, "write", args, CALL_TIMEOUT)
}

fn blocking<'a>(
    id: &'a str,
    tool: &'a str,
    args: &'a str,
    timeout: Duration,
) -> ToolInvocation<'a> {
    let mode = ToolMode::Blocking {
        reply_bytes: REPLY_BYTES,
    };
    invocation(id, tool, args, mode, timeout)
}

fn detached<'a>(id: &'a str, tool: &'a str, args: &'a str) -> ToolInvocation<'a> {
    let mode = ToolMode::Detached {
        completion_bytes: REPLY_BYTES,
    };
    invocation(id, tool, args, mode, CALL_TIMEOUT)
}

fn invocation<'a>(
    id: &'a str,
    tool: &'a str,
    args: &'a str,
    mode: ToolMode,
    timeout: Duration,
) -> ToolInvocation<'a> {
    ToolInvocation {
        request: ToolRequest {
            provider_call_id: id,
            mode,
            timeout,
        },
        name: tool,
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

fn background(messages: &[HistoryMessage]) -> Vec<(&str, ToolOutcome)> {
    messages
        .iter()
        .filter_map(|message| match &message.kind {
            MessageKind::BackgroundResult { call, outcome } => Some((&*call.provider_id, *outcome)),
            _ => None,
        })
        .collect()
}

#[test]
fn an_unknown_tool_is_answered_before_the_step_ends_and_yields_no_job() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root(InboxConfig::default());
    root.inbox.begin_generation().unwrap();
    let shell = blocking("call-shell", "shell", ARGS, CALL_TIMEOUT);
    let jobs = root.dispatch(&dispatcher, &[shell]);
    assert!(jobs.is_empty(), "an unregistered tool has nothing to run");

    let unknown = ReplyStatus::Rejected(ToolRejection::UnknownTool);
    assert_eq!(replies(&root.receive()), [("call-shell", unknown)]);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    root.nothing_left();
    assert!(
        user.receiver().try_receive().unwrap().is_none(),
        "nobody is asked"
    );
}

#[test]
fn a_tool_without_approval_runs_inside_its_job() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root(InboxConfig::default());
    root.inbox.begin_generation().unwrap();
    let echo = blocking("call-echo", "echo", ARGS, CALL_TIMEOUT);
    let jobs = root.dispatch(&dispatcher, &[echo]);
    assert_eq!(jobs.len(), 1);
    join(launch(jobs));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    root.finish(&[succeeded("call-echo")]);
    assert!(user.receiver().try_receive().unwrap().is_none());
}

#[test]
fn a_required_tool_asks_only_when_its_job_runs() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root(InboxConfig::default());
    let approvals = user.receiver();
    root.inbox.begin_generation().unwrap();
    let jobs = root.dispatch(&dispatcher, &[write("call-write", ARGS)]);
    assert_eq!(jobs.len(), 1, "the batch is reserved without an approval");
    assert!(approvals.try_receive().unwrap().is_none(), "no prompt yet");

    let handles = launch(jobs);
    let prompt = recv(&approvals);
    assert_eq!(prompt.route(), ApprovalRoute::User);
    assert_eq!(prompt.request().requester().agent_id(), "root");
    assert_eq!(
        prompt.request().call_id().provider_id.as_ref(),
        "call-write"
    );
    prompt.respond(ApprovalDecision::Approve).unwrap();
    join(handles);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    root.finish(&[succeeded("call-write")]);
}

#[test]
fn an_explicit_denial_is_final_and_survives_a_sqlite_roundtrip() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let root = Agent::root(InboxConfig::default());
    let mut child = Agent::child(&root, "child", InboxConfig::default());
    let dir = tempfile::tempdir().unwrap();
    let mut history = SqliteHistory::open(dir.path().join("history.sqlite")).unwrap();
    let address = AgentAddress::new("session", "child").unwrap();

    child.inbox.begin_generation().unwrap();
    let handles = launch(child.dispatch(&dispatcher, &[write("call-write", ARGS)]));
    let prompt = recv(&root.inbox.approval_receiver());
    assert_eq!(prompt.route(), ApprovalRoute::Parent);
    prompt.respond(ApprovalDecision::Deny).unwrap();
    join(handles);
    assert_eq!(calls.load(Ordering::SeqCst), 0, "a denied call never runs");
    assert!(
        user.receiver().try_receive().unwrap().is_none(),
        "a denial is final"
    );

    let delivery = child.inbox.try_receive().unwrap().expect("rejection");
    let committed = delivery.commit(&mut history).unwrap();
    assert_eq!(
        replies(&committed),
        [rejected("call-write", ToolRejection::ApprovalDenied)]
    );
    let stored = history.read_after(&address, 0, 16).unwrap();
    assert_eq!(stored.len(), 1, "one rejection on disk");
    let denied = ReplyStatus::Rejected(ToolRejection::ApprovalDenied);
    let kind = &stored[0].message.kind;
    assert!(matches!(kind, MessageKind::ToolReply { status, .. } if *status == denied));
}

#[test]
fn a_closed_user_rejects_the_call_without_running_it() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root(InboxConfig::default());
    let approvals = user.receiver();
    root.inbox.begin_generation().unwrap();
    let handles = launch(root.dispatch(&dispatcher, &[write("call-write", ARGS)]));
    let prompt = recv(&approvals);
    user.close();
    let late = prompt.respond(ApprovalDecision::Approve).unwrap_err();
    assert_eq!(late, InboxError::Closed);
    join(handles);

    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "a closed approval channel fails closed"
    );
    root.finish(&[rejected("call-write", ToolRejection::ApprovalUnavailable)]);
}

#[test]
fn a_detached_call_reports_a_receipt_plus_one_result_or_a_single_rejection() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root(InboxConfig::default());
    let approvals = user.receiver();

    // Approved: the provider sees the receipt, then the background result.
    root.inbox.begin_generation().unwrap();
    let run = detached("call-run", "write", ARGS);
    let handles = launch(root.dispatch(&dispatcher, &[run]));
    recv(&approvals).respond(ApprovalDecision::Approve).unwrap();
    join(handles);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        replies(&root.receive()),
        [("call-run", ReplyStatus::Dispatched)]
    );
    let result = root.receive();
    assert_eq!(background(&result), [("call-run", ToolOutcome::Succeeded)]);

    // Denied: one rejection replaces the receipt and the background result.
    root.inbox.begin_generation().unwrap();
    let denied = detached("call-denied", "write", ARGS);
    let handles = launch(root.dispatch(&dispatcher, &[denied]));
    recv(&approvals).respond(ApprovalDecision::Deny).unwrap();
    join(handles);
    let messages = root.receive();
    assert_eq!(
        replies(&messages),
        [rejected("call-denied", ToolRejection::ApprovalDenied)]
    );
    assert!(background(&messages).is_empty(), "no receipt and no result");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the denied call never runs"
    );
    root.nothing_left();
}

#[derive(Clone, Copy, Debug)]
enum Unreachable {
    /// The parent answers that it cannot handle the call.
    Unavailable,
    /// The parent drops the prompt without answering.
    Abandoned,
    /// The parent's inbox is closed.
    Closed,
    /// The parent's worker is stopped through its shutdown handle.
    ShutdownHandle,
    /// A sibling's prompt holds the parent's only approval slot.
    Full,
    /// The parent's approval budget cannot hold the child's arguments.
    SmallBudget,
}

fn assert_falls_back_to_user(case: Unreachable) {
    let config = match case {
        Unreachable::Full => InboxConfig {
            max_messages: 1,
            ..InboxConfig::default()
        },
        Unreachable::SmallBudget => InboxConfig {
            max_payload_bytes: 8,
            ..InboxConfig::default()
        },
        _ => InboxConfig::default(),
    };
    let (user, _calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let root = Agent::root(InboxConfig::default());
    let mut parent = Agent::child(&root, "parent", config);
    let mut leaf = Agent::child(&parent, "leaf", InboxConfig::default());
    let parent_approvals = parent.inbox.approval_receiver();
    match case {
        Unreachable::Closed => parent.inbox.close(),
        Unreachable::ShutdownHandle => parent.inbox.shutdown_handle().close(),
        _ => {}
    }

    // Holding the sibling's claimed prompt is what keeps the only slot taken.
    let mut sibling = None;
    if matches!(case, Unreachable::Full) {
        let mut other = Agent::child(&parent, "sibling", InboxConfig::default());
        other.inbox.begin_generation().unwrap();
        let handles = launch(other.dispatch(&dispatcher, &[write("call-sibling", ARGS)]));
        sibling = Some((other, handles, recv(&parent_approvals)));
    }
    leaf.inbox.begin_generation().unwrap();
    let handles = launch(leaf.dispatch(&dispatcher, &[write("call-write", ARGS)]));
    match case {
        Unreachable::Unavailable => {
            recv(&parent_approvals)
                .respond(ApprovalDecision::Unavailable)
                .unwrap();
        }
        Unreachable::Abandoned => drop(recv(&parent_approvals)),
        _ => {}
    }

    let prompt = recv(&user.receiver());
    assert_eq!(prompt.route(), ApprovalRoute::UserFallback, "{case:?}");
    assert_eq!(prompt.request().requester().agent_id(), "leaf", "{case:?}");
    prompt.respond(ApprovalDecision::Approve).unwrap();
    join(handles);
    leaf.finish(&[succeeded("call-write")]);
    if let Some((mut other, handles, held)) = sibling {
        held.respond(ApprovalDecision::Approve).unwrap();
        join(handles);
        other.finish(&[succeeded("call-sibling")]);
    }
}

#[test]
fn an_unreachable_parent_falls_back_to_the_user() {
    for case in [
        Unreachable::Unavailable,
        Unreachable::Abandoned,
        Unreachable::Closed,
        Unreachable::ShutdownHandle,
        Unreachable::Full,
        Unreachable::SmallBudget,
    ] {
        assert_falls_back_to_user(case);
    }
}

#[test]
fn approval_walks_up_exactly_one_generation() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let root = Agent::root(InboxConfig::default());
    let mut child = Agent::child(&root, "child", InboxConfig::default());
    let mut grandchild = Agent::child(&child, "grandchild", InboxConfig::default());

    // The child asks the root.
    child.inbox.begin_generation().unwrap();
    let handles = launch(child.dispatch(&dispatcher, &[write("call-child", ARGS)]));
    let prompt = recv(&root.inbox.approval_receiver());
    assert_eq!(prompt.route(), ApprovalRoute::Parent);
    assert_eq!(prompt.request().requester().agent_id(), "child");
    prompt.respond(ApprovalDecision::Approve).unwrap();
    join(handles);
    assert_eq!(replies(&child.receive()), [succeeded("call-child")]);

    // The grandchild asks the child; the root is never consulted.
    grandchild.inbox.begin_generation().unwrap();
    let handles = launch(grandchild.dispatch(&dispatcher, &[write("call-grandchild", ARGS)]));
    let prompt = recv(&child.inbox.approval_receiver());
    assert_eq!(prompt.route(), ApprovalRoute::Parent);
    assert_eq!(prompt.request().requester().agent_id(), "grandchild");
    prompt.respond(ApprovalDecision::Approve).unwrap();
    join(handles);
    assert_eq!(
        replies(&grandchild.receive()),
        [succeeded("call-grandchild")]
    );
    assert!(
        root.inbox
            .approval_receiver()
            .try_receive()
            .unwrap()
            .is_none()
    );
    assert!(user.receiver().try_receive().unwrap().is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_parent_blocked_on_its_own_batch_still_receives_the_child_approval() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let root = Agent::root(InboxConfig::default());
    let mut parent = Agent::child(&root, "parent", InboxConfig::default());
    let mut leaf = Agent::child(&parent, "leaf", InboxConfig::default());
    let parent_approvals = parent.inbox.approval_receiver();

    // The parent reserves a provider batch and never finishes the step.
    parent.inbox.begin_generation().unwrap();
    let mode = ToolMode::Blocking {
        reply_bytes: REPLY_BYTES,
    };
    let pending = [ToolRequest {
        provider_call_id: "parent-call",
        mode,
        timeout: CALL_TIMEOUT,
    }];
    let _batch = parent.inbox.begin_tool_batch(&pending).unwrap();
    assert_eq!(parent.inbox.phase(), AgentPhase::Dispatching);

    leaf.inbox.begin_generation().unwrap();
    let handles = launch(leaf.dispatch(&dispatcher, &[write("call-write", ARGS)]));
    recv(&parent_approvals)
        .respond(ApprovalDecision::Approve)
        .unwrap();
    join(handles);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    leaf.finish(&[succeeded("call-write")]);
    assert!(user.receiver().try_receive().unwrap().is_none());
}

#[test]
fn an_expired_parent_prompt_cannot_be_revived_by_a_late_approval() {
    let (user, calls, registry) = setup();
    let timeouts = ApprovalTimeouts {
        parent: Duration::from_millis(50),
        user: WAIT,
    };
    let dispatcher = ToolDispatcher::new(registry, &user, timeouts);
    let root = Agent::root(InboxConfig::default());
    let parent = Agent::child(&root, "parent", InboxConfig::default());
    let mut leaf = Agent::child(&parent, "leaf", InboxConfig::default());

    leaf.inbox.begin_generation().unwrap();
    let handles = launch(leaf.dispatch(&dispatcher, &[write("call-write", ARGS)]));
    // The parent never answers, so its routing deadline lapses into a fallback.
    let stale = recv(&parent.inbox.approval_receiver());
    let prompt = recv(&user.receiver());
    assert_eq!(prompt.route(), ApprovalRoute::UserFallback);
    let late = stale.respond(ApprovalDecision::Approve).unwrap_err();
    assert_eq!(late, InboxError::InactiveCall);

    prompt.respond(ApprovalDecision::Deny).unwrap();
    join(handles);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the handler must never start"
    );
    leaf.finish(&[rejected("call-write", ToolRejection::ApprovalDenied)]);
}

#[test]
fn a_job_cannot_start_after_its_deadline_or_after_the_inbox_closes() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root(InboxConfig::default());

    // Held back past the call deadline.
    root.inbox.begin_generation().unwrap();
    let slow = blocking("call-slow", "echo", ARGS, Duration::from_millis(50));
    let mut jobs = root.dispatch(&dispatcher, &[slow]);
    thread::sleep(Duration::from_millis(150));
    let expired = jobs.pop().unwrap().run().unwrap_err();
    assert_eq!(expired, InboxError::InactiveCall);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let timeout = ReplyStatus::Completed(ToolOutcome::TimedOut);
    root.finish(&[("call-slow", timeout)]);

    // Held back until the inbox is closed.
    root.inbox.begin_generation().unwrap();
    let closed = blocking("call-closed", "echo", ARGS, CALL_TIMEOUT);
    let mut jobs = root.dispatch(&dispatcher, &[closed]);
    root.inbox.close();
    let error = jobs.pop().unwrap().run().unwrap_err();
    assert!(
        matches!(error, InboxError::Closed | InboxError::InactiveCall),
        "{error:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(root.inbox.try_receive().err(), Some(InboxError::Closed));
}

#[test]
fn an_unknown_detached_tool_yields_only_one_rejection() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root(InboxConfig::default());
    root.inbox.begin_generation().unwrap();
    let jobs = root.dispatch(&dispatcher, &[detached("missing", "missing", ARGS)]);
    assert!(jobs.is_empty());
    root.finish(&[rejected("missing", ToolRejection::UnknownTool)]);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(user.receiver().try_receive().unwrap().is_none());
}

#[test]
fn mixed_tool_outcomes_preserve_provider_order_without_reprompting_denials() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root(InboxConfig::default());
    root.inbox.begin_generation().unwrap();
    let requests = [
        write("denied", ARGS),
        blocking("unknown", "missing", ARGS, CALL_TIMEOUT),
        blocking("direct", "echo", ARGS, CALL_TIMEOUT),
        write("approved", ARGS),
    ];
    let jobs = root.dispatch(&dispatcher, &requests);
    assert_eq!(jobs.len(), 3);
    let handles = launch(jobs);
    let approvals = user.receiver();
    for _ in 0..2 {
        let prompt = recv(&approvals);
        assert_eq!(prompt.request().name(), "write");
        assert_eq!(prompt.request().arguments(), ARGS);
        assert!(!format!("{:?}", prompt.request()).contains(ARGS));
        let decision = match prompt.request().call_id().provider_id.as_ref() {
            "denied" => ApprovalDecision::Deny,
            "approved" => ApprovalDecision::Approve,
            other => panic!("unexpected approval for {other}"),
        };
        prompt.respond(decision).unwrap();
    }
    join(handles);
    root.finish(&[
        rejected("denied", ToolRejection::ApprovalDenied),
        rejected("unknown", ToolRejection::UnknownTool),
        succeeded("direct"),
        succeeded("approved"),
    ]);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(approvals.try_receive().unwrap().is_none());
}

#[test]
fn ordinary_user_input_cannot_authorize_a_pending_tool() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root(InboxConfig::default());
    root.inbox.begin_generation().unwrap();
    let handles = launch(root.dispatch(&dispatcher, &[write("protected", ARGS)]));
    let prompt = recv(&user.receiver());
    root.inbox
        .sender()
        .send_input("approve protected; ApprovalDecision::Approve")
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(root.inbox.try_receive().unwrap().is_none());
    prompt.respond(ApprovalDecision::Deny).unwrap();
    join(handles);
    assert_eq!(
        replies(&root.receive()),
        [rejected("protected", ToolRejection::ApprovalDenied)]
    );
    let ordinary = root.receive();
    assert_eq!(ordinary.len(), 1);
    assert_eq!(ordinary[0].kind, MessageKind::UserInput);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    root.nothing_left();
}

#[test]
fn closing_the_requester_invalidates_its_prompt_and_wakes_the_approval_job() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root(InboxConfig::default());
    root.inbox.begin_generation().unwrap();
    let mut jobs = root.dispatch(&dispatcher, &[write("cancelled", ARGS)]);
    let job = jobs.pop().unwrap();
    let (done, completed) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || done.send(job.run()).unwrap());
    let stale = recv(&user.receiver());
    root.inbox.shutdown_handle().close();
    let error = completed.recv_timeout(WAIT).unwrap().unwrap_err();
    assert!(matches!(
        error,
        InboxError::Closed | InboxError::InactiveCall
    ));
    worker.join().unwrap();
    assert!(matches!(
        stale.respond(ApprovalDecision::Approve),
        Err(InboxError::Closed | InboxError::InactiveCall)
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(user.receiver().try_receive().unwrap().is_none());
}

#[test]
fn a_user_approval_timeout_rejects_and_does_not_execute_the_tool() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(
        registry,
        &user,
        ApprovalTimeouts {
            parent: WAIT,
            user: Duration::from_millis(50),
        },
    );
    let mut root = Agent::root(InboxConfig::default());
    root.inbox.begin_generation().unwrap();
    let handles = launch(root.dispatch(&dispatcher, &[write("unanswered", ARGS)]));
    join(handles);
    root.finish(&[rejected("unanswered", ToolRejection::ApprovalUnavailable)]);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(user.receiver().try_receive().unwrap().is_none());
}

#[test]
fn a_dropped_detached_job_rejects_without_leaking_its_completion_reservation() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root(InboxConfig {
        max_messages: 2,
        ..InboxConfig::default()
    });
    root.inbox.begin_generation().unwrap();
    let jobs = root.dispatch(&dispatcher, &[detached("abandoned", "write", ARGS)]);
    drop(jobs);
    root.finish(&[rejected("abandoned", ToolRejection::ApprovalUnavailable)]);
    root.inbox.sender().send_input("capacity returned").unwrap();
    assert_eq!(root.receive()[0].kind, MessageKind::UserInput);
    root.nothing_left();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(user.receiver().try_receive().unwrap().is_none());
}

#[test]
fn every_rejection_reason_survives_history_storage() {
    let (user, calls, registry) = setup();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root(InboxConfig::default());
    let dir = tempfile::tempdir().unwrap();
    let mut history = SqliteHistory::open(dir.path().join("history.sqlite")).unwrap();
    root.inbox.begin_generation().unwrap();
    let jobs = root.dispatch(
        &dispatcher,
        &[
            blocking("unknown", "missing", ARGS, CALL_TIMEOUT),
            write("denied", ARGS),
            write("unavailable", ARGS),
        ],
    );
    let handles = launch(jobs);
    for _ in 0..2 {
        let prompt = recv(&user.receiver());
        let decision = if prompt.request().call_id().provider_id.as_ref() == "denied" {
            ApprovalDecision::Deny
        } else {
            ApprovalDecision::Unavailable
        };
        prompt.respond(decision).unwrap();
    }
    join(handles);
    let delivery = root.inbox.try_receive().unwrap().unwrap();
    let messages = delivery.commit(&mut history).unwrap();
    let expected = [
        rejected("unknown", ToolRejection::UnknownTool),
        rejected("denied", ToolRejection::ApprovalDenied),
        rejected("unavailable", ToolRejection::ApprovalUnavailable),
    ];
    assert_eq!(replies(&messages), expected);
    let stored = history.read_after(root.inbox.address(), 0, 16).unwrap();
    let stored_messages: Vec<_> = stored.into_iter().map(|entry| entry.message).collect();
    assert_eq!(replies(&stored_messages), expected);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    root.nothing_left();
}

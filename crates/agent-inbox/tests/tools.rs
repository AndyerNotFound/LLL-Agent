//! Registry validation and dispatcher failure behavior that the approval
//! routing tests (`tool_approval.rs`) do not cover: write-once registration,
//! argument-safe debug output, oversized results, unusable timeout settings,
//! and panicking handlers.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use agent_inbox::{
    AgentAddress, AgentInbox, ApprovalInbox, ApprovalPolicy, ApprovalTimeouts, HistoryMessage,
    HistoryStore, InboxConfig, InboxError, MessageKind, ReplyStatus, ToolDispatcher,
    ToolInvocation, ToolJob, ToolMode, ToolOutcome, ToolRegistry, ToolRequest,
};

const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const REPLY_BYTES: usize = 512;
/// Tool arguments for every call; must never appear in logs or debug output.
const SECRET_ARGUMENTS: &str = "{\"token\":\"hunter2\"}";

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
    fn root() -> Self {
        let address = AgentAddress::new("session", "root").unwrap();
        Self {
            inbox: AgentInbox::new(address, InboxConfig::default()).unwrap(),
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
        let delivery = self.inbox.try_receive().unwrap().expect("delivery");
        delivery.commit(&mut MemoryHistory).unwrap()
    }
}

fn blocking<'a>(
    id: &'a str,
    tool: &'a str,
    args: &'a str,
    reply_bytes: usize,
) -> ToolInvocation<'a> {
    ToolInvocation {
        request: ToolRequest {
            provider_call_id: id,
            mode: ToolMode::Blocking { reply_bytes },
            timeout: CALL_TIMEOUT,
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

fn statuses(messages: &[HistoryMessage]) -> Vec<(&str, ReplyStatus)> {
    messages
        .iter()
        .filter_map(|message| match &message.kind {
            MessageKind::ToolReply { call, status } => Some((&*call.provider_id, *status)),
            _ => None,
        })
        .collect()
}

/// A fresh registry with one not-required `echo` tool, so failed constructions
/// can be retried without moving the registry away.
fn echo_registry() -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry
        .register(
            "echo",
            ApprovalPolicy::NotRequired,
            |_| Ok("ran".to_owned()),
        )
        .unwrap();
    registry
}

#[test]
fn a_registry_rejects_invalid_names_and_duplicates_without_replacing() {
    let mut registry = ToolRegistry::new();
    let invalid = registry.register("", ApprovalPolicy::NotRequired, |_| Ok(String::new()));
    assert!(invalid.is_err(), "an empty name is not a tool");
    let oversized = "x".repeat(257);
    let invalid = registry.register(&oversized, ApprovalPolicy::NotRequired, |_| {
        Ok(String::new())
    });
    assert!(
        invalid.is_err(),
        "a name over the identifier limit is not a tool"
    );

    let runs = Arc::new(AtomicUsize::new(0));
    let first = Arc::clone(&runs);
    registry
        .register("echo", ApprovalPolicy::NotRequired, move |_| {
            first.fetch_add(1, Ordering::SeqCst);
            Ok("first".to_owned())
        })
        .unwrap();

    let duplicate = registry.register(
        "echo",
        ApprovalPolicy::Required,
        |_| Ok("second".to_owned()),
    );
    assert!(duplicate.is_err(), "registrations never replace");
    assert_eq!(runs.load(Ordering::SeqCst), 0, "the duplicate never ran");

    let user = ApprovalInbox::new();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root();
    root.inbox.begin_generation().unwrap();
    let invocation = blocking("call-echo", "echo", SECRET_ARGUMENTS, REPLY_BYTES);
    join(launch(root.dispatch(&dispatcher, &[invocation])));

    let messages = root.receive();
    assert_eq!(
        statuses(&messages),
        [("call-echo", ReplyStatus::Completed(ToolOutcome::Succeeded))]
    );
    assert_eq!(
        messages[0].payload.as_ref(),
        "first",
        "the original handler survived the duplicate attempt"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 1, "exactly one handler ran");
}

#[test]
fn a_tool_call_debug_counts_arguments_but_never_prints_them() {
    let mut registry = ToolRegistry::new();
    registry
        .register("inspect", ApprovalPolicy::NotRequired, |call| {
            Ok(format!("{call:?}"))
        })
        .unwrap();
    let user = ApprovalInbox::new();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root();
    root.inbox.begin_generation().unwrap();
    let invocation = blocking("call-inspect", "inspect", SECRET_ARGUMENTS, REPLY_BYTES);
    join(launch(root.dispatch(&dispatcher, &[invocation])));

    let messages = root.receive();
    assert_eq!(
        statuses(&messages),
        [(
            "call-inspect",
            ReplyStatus::Completed(ToolOutcome::Succeeded)
        )]
    );
    let rendered = &messages[0].payload;
    assert!(rendered.contains("ToolCall"), "{rendered}");
    assert!(rendered.contains("argument_bytes"), "{rendered}");
    assert!(!rendered.contains("hunter2"), "{rendered}");
    assert!(!rendered.contains("token"), "{rendered}");
}

#[test]
fn an_oversized_result_is_downgraded_to_a_short_failed_result() {
    let mut registry = ToolRegistry::new();
    registry
        .register("big", ApprovalPolicy::NotRequired, |_| Ok("y".repeat(4096)))
        .unwrap();
    let user = ApprovalInbox::new();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root();
    root.inbox.begin_generation().unwrap();
    // The per-call reservation is far smaller than the handler's result.
    let invocation = blocking("call-big", "big", SECRET_ARGUMENTS, 8);
    join(launch(root.dispatch(&dispatcher, &[invocation])));

    let messages = root.receive();
    assert_eq!(
        statuses(&messages),
        [("call-big", ReplyStatus::Completed(ToolOutcome::Failed))]
    );
    assert!(
        messages[0].payload.len() <= 8,
        "the batch must stay drainable: {}",
        messages[0].payload.len()
    );
}

#[test]
fn a_dispatcher_with_unusable_timeouts_reserves_nothing() {
    let user = ApprovalInbox::new();
    let timeouts = ApprovalTimeouts {
        parent: Duration::ZERO,
        user: Duration::from_secs(1),
    };
    let broken = ToolDispatcher::new(echo_registry(), &user, timeouts);
    let mut root = Agent::root();
    root.inbox.begin_generation().unwrap();

    let invocation = blocking("call-echo", "echo", SECRET_ARGUMENTS, REPLY_BYTES);
    let error = broken
        .prepare_batch(&mut root.inbox, &[invocation])
        .unwrap_err();
    assert_eq!(error, InboxError::InvalidTimeout);

    // Nothing was reserved: the same batch still fits a working dispatcher.
    let sound = ToolDispatcher::new(echo_registry(), &user, ApprovalTimeouts::default());
    let invocation = blocking("call-echo", "echo", SECRET_ARGUMENTS, REPLY_BYTES);
    let jobs = sound.prepare_batch(&mut root.inbox, &[invocation]).unwrap();
    assert_eq!(jobs.len(), 1, "the failed attempt reserved no slot");
    root.inbox.finish_step().unwrap();
    join(launch(jobs));
    assert_eq!(
        statuses(&root.receive()),
        [("call-echo", ReplyStatus::Completed(ToolOutcome::Succeeded))]
    );
}

#[test]
fn a_panicking_handler_reports_a_failed_result_without_leaking_the_panic() {
    let mut registry = ToolRegistry::new();
    registry
        .register(
            "boom",
            ApprovalPolicy::NotRequired,
            |_| -> Result<String, String> {
                panic!("leaky {SECRET_ARGUMENTS}");
            },
        )
        .unwrap();
    let user = ApprovalInbox::new();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root();
    root.inbox.begin_generation().unwrap();
    let invocation = blocking("call-boom", "boom", SECRET_ARGUMENTS, REPLY_BYTES);
    join(launch(root.dispatch(&dispatcher, &[invocation])));

    let messages = root.receive();
    assert_eq!(
        statuses(&messages),
        [("call-boom", ReplyStatus::Completed(ToolOutcome::Failed))]
    );
    assert!(
        !messages[0].payload.contains("leaky"),
        "{:?}",
        messages[0].payload
    );
    assert!(
        !messages[0].payload.contains("hunter2"),
        "{:?}",
        messages[0].payload
    );
}

#[test]
fn default_timeouts_give_the_parent_30s_and_the_user_5min() {
    let timeouts = ApprovalTimeouts::default();
    assert_eq!(timeouts.parent, Duration::from_secs(30));
    assert_eq!(timeouts.user, Duration::from_secs(300));
}

#[test]
fn aggregate_argument_overflow_is_rejected_before_any_call_is_reserved() {
    let user = ApprovalInbox::new();
    let dispatcher = ToolDispatcher::new(echo_registry(), &user, ApprovalTimeouts::default());
    let mut root = Agent {
        inbox: AgentInbox::new(
            AgentAddress::new("session", "small").unwrap(),
            InboxConfig {
                max_payload_bytes: 8,
                ..InboxConfig::default()
            },
        )
        .unwrap(),
    };
    root.inbox.begin_generation().unwrap();
    let too_large = [
        blocking("first", "echo", "12345", 0),
        blocking("second", "echo", "67890", 0),
    ];
    assert_eq!(
        dispatcher
            .prepare_batch(&mut root.inbox, &too_large)
            .unwrap_err(),
        InboxError::Full
    );
    let fits = blocking("fits", "echo", "12", 4);
    let jobs = dispatcher.prepare_batch(&mut root.inbox, &[fits]).unwrap();
    root.inbox.finish_step().unwrap();
    join(launch(jobs));
    assert_eq!(
        statuses(&root.receive()),
        [("fits", ReplyStatus::Completed(ToolOutcome::Succeeded))]
    );
}

#[test]
fn a_tool_without_approval_still_runs_when_the_user_channel_is_closed() {
    let user = ApprovalInbox::new();
    let dispatcher = ToolDispatcher::new(echo_registry(), &user, ApprovalTimeouts::default());
    user.close();
    let mut root = Agent::root();
    root.inbox.begin_generation().unwrap();
    let call = blocking("direct", "echo", "{}", REPLY_BYTES);
    join(launch(root.dispatch(&dispatcher, &[call])));
    assert_eq!(
        statuses(&root.receive()),
        [("direct", ReplyStatus::Completed(ToolOutcome::Succeeded))]
    );
}

#[test]
fn a_handler_error_returns_a_failed_reply_without_retrying_execution() {
    let mut registry = ToolRegistry::new();
    registry
        .register("fail", ApprovalPolicy::NotRequired, |_| {
            Err("expected failure".to_owned())
        })
        .unwrap();
    let user = ApprovalInbox::new();
    let dispatcher = ToolDispatcher::new(registry, &user, ApprovalTimeouts::default());
    let mut root = Agent::root();
    root.inbox.begin_generation().unwrap();
    let call = blocking("failed", "fail", "{}", REPLY_BYTES);
    join(launch(root.dispatch(&dispatcher, &[call])));
    let messages = root.receive();
    assert_eq!(
        statuses(&messages),
        [("failed", ReplyStatus::Completed(ToolOutcome::Failed))]
    );
    assert_eq!(messages[0].payload.as_ref(), "expected failure");
    assert!(root.inbox.try_receive().unwrap().is_none());
}

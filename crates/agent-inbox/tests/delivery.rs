use std::{sync::mpsc::sync_channel, thread, time::Duration};

use agent_inbox::{
    AgentAddress, AgentInbox, AgentPhase, HistoryStore, InboxConfig, InboxError, MessageKind,
    ReplyStatus, ToolMode, ToolOutcome, ToolRequest,
};

fn address() -> AgentAddress {
    AgentAddress::new("session", "agent").unwrap()
}

fn inbox(config: InboxConfig) -> AgentInbox {
    AgentInbox::new(address(), config).unwrap()
}

const TIMEOUT: Duration = Duration::from_secs(5);

fn blocking(provider_call_id: &str, reply_bytes: usize) -> ToolRequest<'_> {
    ToolRequest {
        provider_call_id,
        mode: ToolMode::Blocking { reply_bytes },
        timeout: TIMEOUT,
    }
}

fn detached(provider_call_id: &str, completion_bytes: usize) -> ToolRequest<'_> {
    ToolRequest {
        provider_call_id,
        mode: ToolMode::Detached { completion_bytes },
        timeout: TIMEOUT,
    }
}

#[test]
fn idle_delivers_inputs_in_fifo_order() {
    let mut inbox = inbox(InboxConfig::default());
    let sender = inbox.sender();
    let mut history = MemoryHistory;
    inbox.begin_generation().unwrap();
    let first = sender.send_input("first").unwrap();
    let second = sender.send_input("second").unwrap();
    assert!(matches!(inbox.try_receive(), Err(InboxError::WrongPhase)));
    inbox.finish_step().unwrap();
    assert_eq!(inbox.phase(), AgentPhase::Idle);
    for id in [first, second] {
        let committed = inbox
            .try_receive()
            .unwrap()
            .unwrap()
            .commit(&mut history)
            .unwrap();
        assert_eq!(committed[0].id, id);
        assert_eq!(committed[0].kind, MessageKind::UserInput);
    }
    assert!(inbox.try_receive().unwrap().is_none());
}

#[test]
fn batch_waits_for_late_reply_and_preserves_call_order() {
    let mut inbox = inbox(InboxConfig::default());
    let sender = inbox.sender();
    let mut history = MemoryHistory;
    inbox.begin_generation().unwrap();
    let calls = inbox
        .begin_tool_batch(&[blocking("a", 16), blocking("b", 16)])
        .unwrap();
    calls[1]
        .complete(ToolOutcome::Failed, "early failure")
        .unwrap();
    assert_eq!(
        calls[1].complete(ToolOutcome::Succeeded, "duplicate"),
        Err(InboxError::DuplicateReply)
    );
    assert!(matches!(inbox.try_receive(), Err(InboxError::WrongPhase)));
    let input_id = sender.send_input("interleaved input").unwrap();
    inbox.finish_step().unwrap();
    assert!(inbox.try_receive().unwrap().is_none());
    assert_eq!(inbox.begin_generation(), Err(InboxError::PendingDelivery));

    thread::scope(|scope| {
        let late_reply = calls[0].clone();
        scope.spawn(move || {
            late_reply
                .complete(ToolOutcome::Succeeded, "late success")
                .unwrap()
        });
        let events = inbox.receive().unwrap().commit(&mut history).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0].kind,
            MessageKind::ToolReply {
                call: calls[0].call_id().clone(),
                status: ReplyStatus::Completed(ToolOutcome::Succeeded),
            }
        );
        assert_eq!(
            events[1].kind,
            MessageKind::ToolReply {
                call: calls[1].call_id().clone(),
                status: ReplyStatus::Completed(ToolOutcome::Failed),
            }
        );
    });
    let input = inbox
        .try_receive()
        .unwrap()
        .unwrap()
        .commit(&mut history)
        .unwrap();
    assert_eq!(input[0].id, input_id);
    assert_eq!(
        calls[0].complete(ToolOutcome::Succeeded, "late duplicate"),
        Err(InboxError::InactiveCall)
    );
}

#[test]
fn detached_receipt_and_immediate_completion_are_distinct() {
    let mut inbox = inbox(InboxConfig::default());
    let mut history = MemoryHistory;
    inbox.begin_generation().unwrap();
    let calls = inbox.begin_tool_batch(&[detached("call", 16)]).unwrap();
    let call = &calls[0];
    call.complete(ToolOutcome::Succeeded, "finished").unwrap();
    call.dispatched().unwrap();
    assert!(matches!(inbox.try_receive(), Err(InboxError::WrongPhase)));
    inbox.finish_step().unwrap();
    let receipt = inbox
        .try_receive()
        .unwrap()
        .unwrap()
        .commit(&mut history)
        .unwrap();
    assert_eq!(
        receipt[0].kind,
        MessageKind::ToolReply {
            call: call.call_id().clone(),
            status: ReplyStatus::Dispatched,
        }
    );
    let result = inbox
        .try_receive()
        .unwrap()
        .unwrap()
        .commit(&mut history)
        .unwrap();
    assert_eq!(
        result[0].kind,
        MessageKind::BackgroundResult {
            call: call.call_id().clone(),
            outcome: ToolOutcome::Succeeded,
        }
    );
    assert_ne!(receipt[0].id, result[0].id);
    assert_eq!(result[0].payload.as_ref(), "finished");
    assert!(inbox.try_receive().unwrap().is_none());
}

#[test]
fn detached_result_can_arrive_during_later_generation() {
    let mut inbox = inbox(InboxConfig::default());
    let mut history = MemoryHistory;
    inbox.begin_generation().unwrap();
    let calls = inbox.begin_tool_batch(&[detached("call", 16)]).unwrap();
    calls[0].dispatched().unwrap();
    inbox.finish_step().unwrap();
    inbox
        .try_receive()
        .unwrap()
        .unwrap()
        .commit(&mut history)
        .unwrap();
    inbox.begin_generation().unwrap();
    calls[0]
        .complete(ToolOutcome::Cancelled, "cancelled")
        .unwrap();
    assert!(matches!(inbox.try_receive(), Err(InboxError::WrongPhase)));
    inbox.finish_step().unwrap();
    let result = inbox
        .try_receive()
        .unwrap()
        .unwrap()
        .commit(&mut history)
        .unwrap();
    assert!(matches!(
        result[0].kind,
        MessageKind::BackgroundResult {
            outcome: ToolOutcome::Cancelled,
            ..
        }
    ));
}

#[test]
fn rejected_detached_launch_releases_only_its_result_reservation() {
    let mut inbox = inbox(InboxConfig {
        max_messages: 2,
        max_payload_bytes: 4,
        ..InboxConfig::default()
    });
    let sender = inbox.sender();
    let mut history = MemoryHistory;
    inbox.begin_generation().unwrap();
    let calls = inbox.begin_tool_batch(&[detached("detached", 4)]).unwrap();
    assert_eq!(sender.send_input(""), Err(InboxError::Full));
    inbox.finish_step().unwrap();
    assert_eq!(
        calls[0].complete(ToolOutcome::Succeeded, "late"),
        Err(InboxError::InactiveCall)
    );
    sender.send_input("next").unwrap();
    let receipt = inbox
        .try_receive()
        .unwrap()
        .unwrap()
        .commit(&mut history)
        .unwrap();
    assert!(matches!(
        receipt[0].kind,
        MessageKind::ToolReply {
            status: ReplyStatus::DispatchFailed,
            ..
        }
    ));
    let input = inbox
        .try_receive()
        .unwrap()
        .unwrap()
        .commit(&mut history)
        .unwrap();
    assert_eq!(input[0].kind, MessageKind::UserInput);
    assert!(inbox.try_receive().unwrap().is_none());
}

#[test]
fn a_queued_result_confirms_a_detached_launch_without_a_receipt() {
    let mut inbox = inbox(InboxConfig::default());
    let mut history = MemoryHistory;
    inbox.begin_generation().unwrap();
    let calls = inbox.begin_tool_batch(&[detached("detached", 4)]).unwrap();
    calls[0].complete(ToolOutcome::Succeeded, "done").unwrap();
    inbox.finish_step().unwrap();
    let receipt = inbox
        .try_receive()
        .unwrap()
        .unwrap()
        .commit(&mut history)
        .unwrap();
    assert_eq!(
        receipt[0].kind,
        MessageKind::ToolReply {
            call: calls[0].call_id().clone(),
            status: ReplyStatus::Dispatched,
        }
    );
    let result = inbox
        .try_receive()
        .unwrap()
        .unwrap()
        .commit(&mut history)
        .unwrap();
    assert_eq!(result[0].payload.as_ref(), "done");
    assert_eq!(
        result[0].kind,
        MessageKind::BackgroundResult {
            call: calls[0].call_id().clone(),
            outcome: ToolOutcome::Succeeded,
        }
    );
}

#[test]
fn inbox_rejects_capacity_outside_its_hard_limits() {
    for config in [
        InboxConfig {
            max_messages: 1025,
            ..InboxConfig::default()
        },
        InboxConfig {
            max_payload_bytes: 16 * 1024 * 1024 + 1,
            ..InboxConfig::default()
        },
        InboxConfig {
            max_in_memory_bytes: 16 * 1024 * 1024 + 1,
            ..InboxConfig::default()
        },
        InboxConfig {
            max_tool_output_bytes: 0,
            ..InboxConfig::default()
        },
        InboxConfig {
            max_tool_output_bytes: 16 * 1024 * 1024 + 1,
            ..InboxConfig::default()
        },
    ] {
        assert!(matches!(
            AgentInbox::new(address(), config),
            Err(InboxError::InvalidConfig)
        ));
    }
}

#[test]
fn capacity_accounts_for_bytes_until_commit_and_rejects_oversize_replies() {
    let mut inbox = inbox(InboxConfig {
        max_messages: 3,
        max_payload_bytes: 4,
        ..InboxConfig::default()
    });
    let sender = inbox.sender();
    let mut history = MemoryHistory;
    inbox.begin_generation().unwrap();
    let calls = inbox.begin_tool_batch(&[blocking("call", 3)]).unwrap();
    sender.send_input("a").unwrap();
    assert_eq!(sender.send_input("b"), Err(InboxError::Full));
    assert_eq!(
        calls[0].complete(ToolOutcome::Succeeded, "你好"),
        Err(InboxError::PayloadTooLarge)
    );
    calls[0].complete(ToolOutcome::Succeeded, "好").unwrap();
    inbox.finish_step().unwrap();
    let delivery = inbox.try_receive().unwrap().unwrap();
    assert_eq!(sender.send_input("b"), Err(InboxError::Full));
    delivery.commit(&mut history).unwrap();
    sender.send_input("新").unwrap();
}

#[test]
fn invalid_batches_reserve_nothing() {
    let mut inbox = inbox(InboxConfig {
        max_messages: 2,
        max_payload_bytes: 4,
        ..InboxConfig::default()
    });
    inbox.begin_generation().unwrap();
    assert!(matches!(
        inbox.begin_tool_batch(&[blocking("x", 1), blocking("x", 2)]),
        Err(InboxError::DuplicateProviderCallId)
    ));
    assert!(matches!(
        inbox.begin_tool_batch(&[blocking("a", 3), blocking("b", 2)]),
        Err(InboxError::Full)
    ));
    assert!(matches!(
        inbox.begin_tool_batch(&[ToolRequest {
            timeout: Duration::ZERO,
            ..blocking("x", 1)
        }]),
        Err(InboxError::InvalidTimeout)
    ));
    assert_eq!(inbox.phase(), AgentPhase::Generating);
    let calls = inbox
        .begin_tool_batch(&[blocking("a", 2), blocking("b", 2)])
        .unwrap();
    assert_ne!(calls[0].call_id().uid, calls[1].call_id().uid);
    assert_eq!(inbox.sender().send_input(""), Err(InboxError::Full));
}

#[test]
fn timeout_closes_a_missing_reply_and_recovers_its_reservation() {
    let mut inbox = inbox(InboxConfig {
        max_messages: 1,
        max_payload_bytes: 4,
        ..InboxConfig::default()
    });
    let mut history = MemoryHistory;
    inbox.begin_generation().unwrap();
    let calls = inbox
        .begin_tool_batch(&[ToolRequest {
            timeout: Duration::from_millis(20),
            ..blocking("missing", 4)
        }])
        .unwrap();
    inbox.finish_step().unwrap();
    let events = inbox.receive().unwrap().commit(&mut history).unwrap();
    assert!(matches!(
        events[0].kind,
        MessageKind::ToolReply {
            status: ReplyStatus::Completed(ToolOutcome::TimedOut),
            ..
        }
    ));
    assert_eq!(
        calls[0].complete(ToolOutcome::Succeeded, "late"),
        Err(InboxError::InactiveCall)
    );
    inbox.sender().send_input("next").unwrap();
}

#[test]
fn supervisor_shutdown_wakes_an_idle_receiver() {
    let mut inbox = inbox(InboxConfig::default());
    let sender = inbox.sender();
    let shutdown = inbox.shutdown_handle();
    let (started, wait_for_start) = sync_channel(0);
    let (exited, wait_for_exit) = sync_channel(1);
    let worker = thread::spawn(move || {
        started.send(()).unwrap();
        exited
            .send(matches!(inbox.receive(), Err(InboxError::Closed)))
            .unwrap();
    });
    wait_for_start.recv_timeout(TIMEOUT).unwrap();
    shutdown.close();
    assert!(wait_for_exit.recv_timeout(TIMEOUT).unwrap());
    assert_eq!(sender.send_input("after shutdown"), Err(InboxError::Closed));
    worker.join().unwrap();
}

struct MemoryHistory;

impl HistoryStore for MemoryHistory {
    type Error = std::convert::Infallible;

    fn commit(
        &mut self,
        _: &AgentAddress,
        _: &[agent_inbox::HistoryMessage],
    ) -> Result<(), Self::Error> {
        Ok(())
    }
}

use std::time::Duration;

use agent_inbox::{
    AgentAddress, AgentInbox, AgentPhase, DeliveryFailureStage, HistoryMessage, HistoryStore,
    InboxConfig, InboxError, MessageKind, ReplyStatus, SqliteHistory, ToolMode, ToolOutcome,
    ToolRequest,
};

const RETRY_DELAY: Duration = Duration::from_millis(1);
const TIMEOUT: Duration = Duration::from_secs(5);

fn address() -> AgentAddress {
    AgentAddress::new("session", "agent").unwrap()
}

fn retrying_config() -> InboxConfig {
    InboxConfig {
        history_retry_delay: RETRY_DELAY,
        ..InboxConfig::default()
    }
}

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
fn lost_commit_acknowledgements_pause_then_resume_the_same_batch() {
    let dir = tempfile::tempdir().unwrap();
    let address = address();
    let mut history = SqliteHistory::open(dir.path().join("history.sqlite")).unwrap();
    let mut inbox = AgentInbox::new_in(
        address.clone(),
        InboxConfig {
            max_messages: 3,
            max_payload_bytes: 64,
            max_in_memory_bytes: 8,
            max_tool_output_bytes: 32,
            history_retry_delay: RETRY_DELAY,
            ..InboxConfig::default()
        },
        dir.path(),
    )
    .unwrap();
    let sender = inbox.sender();
    inbox.begin_generation().unwrap();
    let requests = [blocking("call-a", 8), blocking("call-b", 32)];
    let calls = inbox.begin_tool_batch(&requests).unwrap();
    // The first reply stays resident; the second exceeds the memory budget and is
    // staged in a spill file that every attempt has to read back.
    calls[1]
        .complete(ToolOutcome::Succeeded, "spilled reply")
        .unwrap();
    calls[0].complete(ToolOutcome::Succeeded, "ok").unwrap();
    let input_id = sender.send_input("queued input").unwrap();
    inbox.finish_step().unwrap();

    let delivery = inbox.try_receive().unwrap().expect("provider batch");
    let expected = delivery.messages().to_vec();
    assert_eq!(expected.len(), 2);
    assert_eq!(expected[0].payload.as_ref(), "ok");
    assert_eq!(
        expected[0].kind,
        MessageKind::ToolReply {
            call: calls[0].call_id().clone(),
            status: ReplyStatus::Completed(ToolOutcome::Succeeded),
        }
    );
    assert_eq!(expected[1].payload.as_ref(), "spilled reply");
    assert_eq!(
        expected[1].kind,
        MessageKind::ToolReply {
            call: calls[1].call_id().clone(),
            status: ReplyStatus::Completed(ToolOutcome::Succeeded),
        }
    );

    // Four attempts: every transaction lands, but the acknowledgement is lost.
    let mut lost = LostAcknowledgements {
        history: &mut history,
        remaining: 4,
    };
    assert_eq!(delivery.commit(&mut lost), Err("acknowledgement lost"));
    for _ in 0..3 {
        let delivery = inbox.receive().unwrap();
        assert_eq!(delivery.messages(), expected.as_slice());
        assert_eq!(delivery.commit(&mut lost), Err("acknowledgement lost"));
    }

    assert!(matches!(
        inbox.try_receive(),
        Err(InboxError::DeliveryPaused)
    ));
    assert!(matches!(inbox.receive(), Err(InboxError::DeliveryPaused)));
    assert_eq!(inbox.begin_generation(), Err(InboxError::PendingDelivery));
    let failure = inbox.failed_delivery().expect("paused delivery report");
    assert!(matches!(failure.stage, DeliveryFailureStage::HistoryCommit));
    assert_eq!(
        failure.message_ids.to_vec(),
        expected
            .iter()
            .map(|message| message.id)
            .collect::<Vec<_>>()
    );

    // The paused inbox still owns the batch and the queued input.
    assert_eq!(sender.send_input("blocked"), Err(InboxError::Full));
    let other_address = AgentAddress::new("session", "other").unwrap();
    let mut other = AgentInbox::new(other_address, InboxConfig::default()).unwrap();
    let other_id = other.sender().send_input("healthy").unwrap();
    let delivered = other
        .try_receive()
        .unwrap()
        .expect("healthy delivery")
        .commit(&mut MemoryHistory)
        .unwrap();
    assert_eq!(delivered[0].id, other_id);

    assert_eq!(inbox.retry_failed_delivery(), Ok(true));
    assert!(inbox.failed_delivery().is_none());
    assert_eq!(inbox.retry_failed_delivery(), Ok(false));
    let delivery = inbox.try_receive().unwrap().expect("immediately eligible");
    assert_eq!(delivery.messages(), expected.as_slice());
    assert_eq!(delivery.commit(&mut lost).unwrap(), expected);

    let entries = lost.history.read_after(&address, 0, 10).unwrap();
    assert_eq!(entries.len(), 2);
    for message in &expected {
        let rows = entries.iter().filter(|row| row.message.id == message.id);
        assert_eq!(rows.count(), 1);
    }
    assert_eq!(entries[0].message, expected[0]);
    assert_eq!(entries[1].message, expected[1]);

    let input = inbox
        .try_receive()
        .unwrap()
        .expect("queued input is deliverable")
        .commit(&mut lost)
        .unwrap();
    assert_eq!(input.len(), 1);
    assert_eq!(input[0].id, input_id);
    assert_eq!(input[0].kind, MessageKind::UserInput);
    assert_eq!(input[0].payload.as_ref(), "queued input");
    assert_eq!(lost.history.read_after(&address, 0, 10).unwrap().len(), 3);
    sender.send_input("after recovery").unwrap();
}

#[test]
fn model_retry_uses_committed_history_and_keeps_the_detached_call_uid() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.sqlite");
    let address = address();
    let mut history = SqliteHistory::open(&path).unwrap();
    let mut inbox = AgentInbox::new(address.clone(), InboxConfig::default()).unwrap();

    inbox.begin_generation().unwrap();
    let calls = inbox.begin_tool_batch(&[detached("tool-1", 32)]).unwrap();
    let call = calls[0].call_id().clone();
    calls[0].dispatched().unwrap();
    inbox.finish_step().unwrap();
    let receipt = inbox
        .try_receive()
        .unwrap()
        .expect("dispatch receipt")
        .commit(&mut history)
        .unwrap();
    assert_eq!(receipt.len(), 1);
    assert_eq!(
        receipt[0].kind,
        MessageKind::ToolReply {
            call: call.clone(),
            status: ReplyStatus::Dispatched,
        }
    );

    // The next model request fails without dispatching anything, so the loop
    // returns to Idle and rebuilds its context from the committed history.
    inbox.begin_generation().unwrap();
    inbox.finish_step().unwrap();
    assert_eq!(inbox.phase(), AgentPhase::Idle);
    assert!(inbox.failed_delivery().is_none());
    let entries = history.read_after(&address, 0, 10).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].message, receipt[0]);
    inbox.begin_generation().unwrap();

    // The worker launched before that failure still completes under its first UID.
    calls[0]
        .complete(ToolOutcome::Succeeded, "late result")
        .unwrap();
    assert!(matches!(inbox.try_receive(), Err(InboxError::WrongPhase)));
    inbox.finish_step().unwrap();
    let result = inbox
        .try_receive()
        .unwrap()
        .expect("detached completion")
        .commit(&mut history)
        .unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].payload.as_ref(), "late result");
    assert_eq!(
        result[0].kind,
        MessageKind::BackgroundResult {
            call: call.clone(),
            outcome: ToolOutcome::Succeeded,
        }
    );

    // A restarted loop reads both events back in commit order.
    drop(inbox);
    drop(history);
    let reopened = SqliteHistory::open(&path).unwrap();
    let stored: Vec<HistoryMessage> = reopened
        .read_after(&address, 0, 10)
        .unwrap()
        .into_iter()
        .map(|entry| entry.message)
        .collect();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0], receipt[0]);
    assert_eq!(stored[1], result[0]);
    assert_eq!(
        stored[1].kind,
        MessageKind::BackgroundResult {
            call,
            outcome: ToolOutcome::Succeeded,
        }
    );
}

#[test]
fn dropped_deliveries_exhaust_the_budget_until_a_manual_reset() {
    let mut inbox = AgentInbox::new(address(), retrying_config()).unwrap();
    let sender = inbox.sender();
    let id = sender.send_input("payload").unwrap();
    for _ in 0..4 {
        let delivery = inbox.receive().unwrap();
        assert_eq!(delivery.messages()[0].id, id);
        drop(delivery);
    }
    assert!(matches!(
        inbox.try_receive(),
        Err(InboxError::DeliveryPaused)
    ));
    let failure = inbox.failed_delivery().expect("paused delivery report");
    assert!(matches!(failure.stage, DeliveryFailureStage::Uncommitted));
    assert_eq!(failure.message_ids.to_vec(), vec![id]);

    assert_eq!(inbox.retry_failed_delivery(), Ok(true));
    assert!(inbox.failed_delivery().is_none());
    assert_eq!(inbox.retry_failed_delivery(), Ok(false));
    let delivery = inbox.try_receive().unwrap().expect("immediately eligible");
    assert_eq!(delivery.messages()[0].id, id);
    let committed = delivery.commit(&mut MemoryHistory).unwrap();
    assert_eq!(committed[0].id, id);
    assert!(inbox.try_receive().unwrap().is_none());

    inbox.close();
    assert!(matches!(
        inbox.retry_failed_delivery(),
        Err(InboxError::Closed)
    ));
}

/// Writes the selection, then reports failure for the first `remaining` commits so
/// the retry path sees a durable transaction whose acknowledgement was lost.
struct LostAcknowledgements<'a> {
    history: &'a mut SqliteHistory,
    remaining: usize,
}

impl HistoryStore for LostAcknowledgements<'_> {
    type Error = &'static str;

    fn commit(
        &mut self,
        address: &AgentAddress,
        messages: &[HistoryMessage],
    ) -> Result<(), Self::Error> {
        self.history.commit(address, messages).unwrap();
        if self.remaining == 0 {
            return Ok(());
        }
        self.remaining -= 1;
        Err("acknowledgement lost")
    }
}

struct MemoryHistory;

impl HistoryStore for MemoryHistory {
    type Error = std::convert::Infallible;

    fn commit(&mut self, _: &AgentAddress, _: &[HistoryMessage]) -> Result<(), Self::Error> {
        Ok(())
    }
}

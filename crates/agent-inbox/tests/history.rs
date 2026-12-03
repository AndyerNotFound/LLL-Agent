use std::time::Duration;

use agent_inbox::{
    AgentAddress, AgentInbox, HistoryMessage, HistoryStore, InboxConfig, InboxError, MessageKind,
    ReplyStatus, SqliteHistory, SqliteHistoryError, ToolMode, ToolOutcome, ToolRequest,
};

#[test]
fn only_committed_events_survive_an_inbox_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.sqlite");
    let address = AgentAddress::new("session", "parent").unwrap();
    let (read, unread);
    let stale_reply;
    {
        let mut history = SqliteHistory::open(&path).unwrap();
        let mut inbox = AgentInbox::new(address.clone(), InboxConfig::default()).unwrap();
        let sender = inbox.sender();
        read = sender.send_input("delivered").unwrap();
        unread = sender.send_input("not delivered").unwrap();
        assert!(history.read_after(&address, 0, 10).unwrap().is_empty());
        inbox
            .try_receive()
            .unwrap()
            .unwrap()
            .commit(&mut history)
            .unwrap();
        {
            let pending = inbox.try_receive().unwrap().unwrap();
            assert_eq!(pending.messages()[0].id, unread);
        }
        inbox.close();
        let mut another = AgentInbox::new(address.clone(), InboxConfig::default()).unwrap();
        another.begin_generation().unwrap();
        stale_reply = another
            .begin_tool_batch(&[ToolRequest {
                provider_call_id: "tool-call",
                mode: ToolMode::Blocking { reply_bytes: 8 },
                timeout: Duration::from_secs(5),
            }])
            .unwrap()
            .remove(0);
    }
    let mut next = AgentInbox::new(address.clone(), InboxConfig::default()).unwrap();
    assert!(next.try_receive().unwrap().is_none());
    assert_eq!(
        stale_reply.complete(ToolOutcome::Succeeded, "old"),
        Err(InboxError::Closed)
    );
    let history = SqliteHistory::open(&path).unwrap();
    let entries = history.read_after(&address, 0, 10).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].message.id, read);
    assert_ne!(entries[0].message.id, unread);
}

#[test]
fn retry_after_lost_commit_ack_appends_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let address = AgentAddress::new("session", "agent").unwrap();
    let mut history = SqliteHistory::open(dir.path().join("history.sqlite")).unwrap();
    for max_in_memory_bytes in [0, InboxConfig::default().max_in_memory_bytes] {
        let mut inbox = AgentInbox::new_in(
            address.clone(),
            InboxConfig {
                max_messages: 1,
                max_in_memory_bytes,
                history_retry_delay: Duration::from_millis(1),
                ..InboxConfig::default()
            },
            dir.path(),
        )
        .unwrap();
        let sender = inbox.sender();
        let id = sender.send_input("payload").unwrap();
        let delivery = inbox.try_receive().unwrap().unwrap();
        let expected = delivery.messages()[0].clone();
        assert_eq!(
            delivery.commit(&mut LostAcknowledgement(&mut history)),
            Err("acknowledgement lost")
        );
        assert_eq!(sender.send_input("still full"), Err(InboxError::Full));
        assert_eq!(inbox.begin_generation(), Err(InboxError::PendingDelivery));
        let retry = inbox.receive().unwrap();
        assert_eq!(retry.messages()[0], expected);
        retry.commit(&mut history).unwrap();
        let entries = history.read_after(&address, 0, 10).unwrap();
        assert_eq!(entries.iter().filter(|row| row.message.id == id).count(), 1);
        assert_eq!(entries.last().unwrap().message, expected);
        assert!(inbox.try_receive().unwrap().is_none());
        sender.send_input("room available").unwrap();
    }
}

#[test]
fn batch_conflict_rolls_back_other_inserts_and_keeps_addresses_isolated() {
    let dir = tempfile::tempdir().unwrap();
    let parent = AgentAddress::new("session", "parent").unwrap();
    let child = AgentAddress::new("session", "child").unwrap();
    let mut history = SqliteHistory::open(dir.path().join("history.sqlite")).unwrap();
    let mut parent_inbox = AgentInbox::new(parent.clone(), InboxConfig::default()).unwrap();
    let mut child_inbox = AgentInbox::new(child.clone(), InboxConfig::default()).unwrap();
    parent_inbox.sender().send_input("parent").unwrap();
    child_inbox.sender().send_input("child").unwrap();
    let mut parent_event = parent_inbox
        .try_receive()
        .unwrap()
        .unwrap()
        .commit(&mut history)
        .unwrap()
        .remove(0);
    let child_delivery = child_inbox.try_receive().unwrap().unwrap();
    let child_event = child_delivery.messages()[0].clone();
    let batch = [child_event, parent_event.clone()];
    assert!(
        matches!(history.commit(&child, &batch), Err(SqliteHistoryError::ConflictingMessage(id)) if id == parent_event.id)
    );
    assert!(history.read_after(&child, 0, 10).unwrap().is_empty());
    child_delivery.commit(&mut history).unwrap();
    parent_event.payload = "changed".into();
    assert!(matches!(
        history.commit(&parent, &[parent_event]),
        Err(SqliteHistoryError::ConflictingMessage(_))
    ));
    let parent_rows = history.read_after(&parent, 0, 1).unwrap();
    assert_eq!(parent_rows[0].message.payload.as_ref(), "parent");
    assert!(
        history
            .read_after(&parent, parent_rows[0].sequence, 1)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        history.read_after(&child, 0, 10).unwrap()[0]
            .message
            .payload
            .as_ref(),
        "child"
    );
}

#[test]
fn sqlite_preserves_tool_metadata_and_provider_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.sqlite");
    let address = AgentAddress::new("session", "agent").unwrap();
    let mut inbox = AgentInbox::new(address.clone(), InboxConfig::default()).unwrap();
    let mut history = SqliteHistory::open(&path).unwrap();
    let timeout = Duration::from_secs(5);
    inbox.begin_generation().unwrap();
    let calls = inbox
        .begin_tool_batch(&[
            ToolRequest {
                provider_call_id: "blocking",
                mode: ToolMode::Blocking { reply_bytes: 4 },
                timeout,
            },
            ToolRequest {
                provider_call_id: "detached",
                mode: ToolMode::Detached {
                    completion_bytes: 4,
                },
                timeout,
            },
        ])
        .unwrap();
    calls[1].dispatched().unwrap();
    calls[1].complete(ToolOutcome::Cancelled, "").unwrap();
    calls[0].complete(ToolOutcome::Failed, "fail").unwrap();
    inbox.finish_step().unwrap();
    let mut expected = inbox
        .try_receive()
        .unwrap()
        .unwrap()
        .commit(&mut history)
        .unwrap();
    expected.extend(
        inbox
            .try_receive()
            .unwrap()
            .unwrap()
            .commit(&mut history)
            .unwrap(),
    );
    drop(history);
    let reopened = SqliteHistory::open(&path).unwrap();
    let events: Vec<_> = reopened
        .read_after(&address, 0, 10)
        .unwrap()
        .into_iter()
        .map(|entry| entry.message)
        .collect();
    assert_eq!(events, expected);
    assert!(matches!(
        events[0].kind,
        MessageKind::ToolReply {
            status: ReplyStatus::Completed(ToolOutcome::Failed),
            ..
        }
    ));
    assert!(matches!(
        events[1].kind,
        MessageKind::ToolReply {
            status: ReplyStatus::Dispatched,
            ..
        }
    ));
    assert!(matches!(
        events[2].kind,
        MessageKind::BackgroundResult {
            outcome: ToolOutcome::Cancelled,
            ..
        }
    ));
}

#[test]
fn history_pages_limit_rows_and_continue_after_the_last_returned_sequence() {
    let dir = tempfile::tempdir().unwrap();
    let address = AgentAddress::new("session", "agent").unwrap();
    let mut history = SqliteHistory::open(dir.path().join("history.sqlite")).unwrap();
    let messages: Vec<_> = (0..257)
        .map(|_| HistoryMessage {
            id: uuid::Uuid::new_v4(),
            kind: MessageKind::UserInput,
            payload: "small".into(),
        })
        .collect();
    history.commit(&address, &messages).unwrap();
    let page = history.read_after(&address, 0, u32::MAX).unwrap();
    assert_eq!(page.len(), 256);
    let next = history
        .read_after(&address, page.last().unwrap().sequence, u32::MAX)
        .unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].message.id, messages[256].id);
}

#[test]
fn history_byte_limits_apply_to_page_reads_and_atomic_writes() {
    let dir = tempfile::tempdir().unwrap();
    let address = AgentAddress::new("session", "agent").unwrap();
    let mut history = SqliteHistory::open(dir.path().join("history.sqlite")).unwrap();
    let first = HistoryMessage {
        id: uuid::Uuid::new_v4(),
        kind: MessageKind::UserInput,
        payload: "é".repeat(5 * 1024 * 1024).into_boxed_str(),
    };
    let second = HistoryMessage {
        id: uuid::Uuid::new_v4(),
        ..first.clone()
    };
    let messages = [first, second];
    assert!(matches!(
        history.commit(&address, &messages),
        Err(SqliteHistoryError::BatchTooLarge)
    ));
    assert!(history.read_after(&address, 0, 10).unwrap().is_empty());
    for message in &messages {
        history
            .commit(&address, std::slice::from_ref(message))
            .unwrap();
    }
    let page = history.read_after(&address, 0, 10).unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].message.id, messages[0].id);
    let next = history.read_after(&address, page[0].sequence, 10).unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].message.id, messages[1].id);
}

#[test]
fn sqlite_history_requires_a_persistent_path() {
    for path in ["", ":memory:"] {
        assert!(matches!(
            SqliteHistory::open(path),
            Err(SqliteHistoryError::NonPersistentPath)
        ));
    }
}

#[test]
fn an_incompatible_history_schema_is_rejected_at_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE agent_inbox_history (
             sequence INTEGER PRIMARY KEY,
             session_id TEXT, agent_id TEXT, message_id BLOB,
             kind TEXT, call_uid BLOB, provider_id TEXT, status TEXT, payload TEXT
         );",
    )
    .unwrap();
    drop(db);
    assert!(matches!(
        SqliteHistory::open(&path),
        Err(SqliteHistoryError::Sqlite(_))
    ));
}

struct LostAcknowledgement<'a>(&'a mut SqliteHistory);

impl HistoryStore for LostAcknowledgement<'_> {
    type Error = &'static str;

    fn commit(
        &mut self,
        address: &AgentAddress,
        messages: &[HistoryMessage],
    ) -> Result<(), Self::Error> {
        self.0.commit(address, messages).unwrap();
        Err("acknowledgement lost")
    }
}

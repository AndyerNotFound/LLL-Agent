use std::{fs, io::ErrorKind, time::Duration};

use agent_inbox::{
    AgentAddress, AgentInbox, InboxConfig, InboxError, MessageKind, ReplyStatus, SqliteHistory,
    ToolMode, ToolOutcome, ToolRequest,
};

const DEFAULT_OUTPUT_LIMIT: usize = 16 * 1024;
const TRUNCATION_MARKER: &str = "\n[truncated]";

fn address() -> AgentAddress {
    AgentAddress::new("session", "agent").unwrap()
}

fn request(provider_call_id: &str, mode: ToolMode) -> ToolRequest<'_> {
    ToolRequest {
        provider_call_id,
        mode,
        timeout: Duration::from_secs(5),
    }
}

#[test]
fn failed_user_spill_releases_both_capacity_charges() {
    let dir = tempfile::tempdir().unwrap();
    let spill_dir = dir.path().join("spill");
    let address = address();
    let mut history = SqliteHistory::open(dir.path().join("history.sqlite")).unwrap();
    let payload = "水面🌊";
    let mut inbox = AgentInbox::new_in(
        address.clone(),
        InboxConfig {
            max_messages: 1,
            max_payload_bytes: payload.len(),
            max_in_memory_bytes: 2,
            ..InboxConfig::default()
        },
        &spill_dir,
    )
    .unwrap();
    let sender = inbox.sender();

    assert_eq!(
        sender.send_input(payload),
        Err(InboxError::SpillWrite(ErrorKind::NotFound))
    );
    assert!(inbox.try_receive().unwrap().is_none());
    fs::create_dir(&spill_dir).unwrap();
    let id = sender.send_input(payload).unwrap();
    let delivery = inbox.try_receive().unwrap().unwrap();
    assert_eq!(delivery.messages()[0].id, id);
    assert_eq!(delivery.messages()[0].payload.as_ref(), payload);
    assert_eq!(sender.send_input(""), Err(InboxError::Full));
    let committed = delivery.commit(&mut history).unwrap();
    assert_eq!(
        history.read_after(&address, 0, 10).unwrap()[0].message,
        committed[0]
    );
    sender.send_input(payload).unwrap();
}

#[test]
fn default_result_limit_applies_to_blocking_and_background_spills() {
    let dir = tempfile::tempdir().unwrap();
    let address = address();
    let mut history = SqliteHistory::open(dir.path().join("history.sqlite")).unwrap();
    let config = InboxConfig {
        max_in_memory_bytes: 0,
        max_payload_bytes: 3 * DEFAULT_OUTPUT_LIMIT,
        ..InboxConfig::default()
    };
    assert_eq!(config.max_tool_output_bytes, DEFAULT_OUTPUT_LIMIT);
    let mut inbox = AgentInbox::new_in(address.clone(), config, dir.path()).unwrap();
    let blocking = ToolMode::Blocking {
        reply_bytes: usize::MAX,
    };
    inbox.begin_generation().unwrap();
    let calls = inbox
        .begin_tool_batch(&[
            request("exact", blocking),
            request("long", blocking),
            request(
                "background",
                ToolMode::Detached {
                    completion_bytes: usize::MAX,
                },
            ),
        ])
        .unwrap();
    let exact = "é".repeat(DEFAULT_OUTPUT_LIMIT / "é".len());
    let long = "x".repeat(DEFAULT_OUTPUT_LIMIT + 1);
    let wide = "水".repeat(DEFAULT_OUTPUT_LIMIT / "水".len() + 1);
    calls[2].dispatched().unwrap();
    calls[2].complete(ToolOutcome::Failed, &wide).unwrap();
    calls[1].complete(ToolOutcome::Succeeded, &long).unwrap();
    calls[0].complete(ToolOutcome::Succeeded, &exact).unwrap();
    inbox.finish_step().unwrap();

    let replies = inbox
        .try_receive()
        .unwrap()
        .unwrap()
        .commit(&mut history)
        .unwrap();
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[0].payload.as_ref(), exact.as_str());
    assert_eq!(replies[1].payload.len(), DEFAULT_OUTPUT_LIMIT);
    let prefix = DEFAULT_OUTPUT_LIMIT - TRUNCATION_MARKER.len();
    assert_eq!(
        replies[1].payload.as_ref(),
        format!("{}{TRUNCATION_MARKER}", "x".repeat(prefix))
    );
    assert_eq!(
        replies[2].kind,
        MessageKind::ToolReply {
            call: calls[2].call_id().clone(),
            status: ReplyStatus::Dispatched,
        }
    );
    let background = inbox
        .try_receive()
        .unwrap()
        .unwrap()
        .commit(&mut history)
        .unwrap();
    assert_eq!(background.len(), 1);
    assert_eq!(
        background[0].kind,
        MessageKind::BackgroundResult {
            call: calls[2].call_id().clone(),
            outcome: ToolOutcome::Failed,
        }
    );
    assert_eq!(
        background[0].payload.as_ref(),
        format!("{}{TRUNCATION_MARKER}", "水".repeat(prefix / "水".len()))
    );
    let stored = history.read_after(&address, 0, 10).unwrap();
    assert!(
        stored
            .iter()
            .map(|entry| &entry.message)
            .eq(replies.iter().chain(&background))
    );
}

#[test]
fn failed_tool_spill_keeps_its_reservation_and_can_be_retried() {
    let dir = tempfile::tempdir().unwrap();
    let spill_dir = dir.path().join("spill");
    let mut history = SqliteHistory::open(dir.path().join("history.sqlite")).unwrap();
    let mut inbox = AgentInbox::new_in(
        address(),
        InboxConfig {
            max_messages: 2,
            max_payload_bytes: 5,
            max_in_memory_bytes: 0,
            max_tool_output_bytes: 5,
            ..InboxConfig::default()
        },
        &spill_dir,
    )
    .unwrap();
    let sender = inbox.sender();
    inbox.begin_generation().unwrap();
    let calls = inbox
        .begin_tool_batch(&[request("tool", ToolMode::Blocking { reply_bytes: 9 })])
        .unwrap();
    let call = &calls[0];
    inbox.finish_step().unwrap();

    assert_eq!(
        call.complete(ToolOutcome::Succeeded, "ab海🌊"),
        Err(InboxError::SpillWrite(ErrorKind::NotFound))
    );
    assert!(inbox.try_receive().unwrap().is_none());
    assert_eq!(sender.send_input("a"), Err(InboxError::Full));
    fs::create_dir(&spill_dir).unwrap();
    call.complete(ToolOutcome::Succeeded, "ab海🌊").unwrap();
    let delivery = inbox.try_receive().unwrap().unwrap();
    assert_eq!(delivery.messages()[0].payload.as_ref(), "ab...");
    assert_eq!(
        delivery.messages()[0].kind,
        MessageKind::ToolReply {
            call: call.call_id().clone(),
            status: ReplyStatus::Completed(ToolOutcome::Succeeded),
        }
    );
    assert_eq!(sender.send_input("a"), Err(InboxError::Full));
    delivery.commit(&mut history).unwrap();
    sender.send_input("12345").unwrap();
}

#[cfg(target_os = "linux")]
fn spill_descriptors(directory: &std::path::Path) -> impl Iterator<Item = std::path::PathBuf> {
    fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(move |entry| {
            let descriptor = entry.path();
            fs::read_link(&descriptor)
                .ok()?
                .starts_with(directory)
                .then_some(descriptor)
        })
}

#[cfg(target_os = "linux")]
#[test]
fn committing_and_closing_release_anonymous_spill_files() {
    let dir = tempfile::tempdir().unwrap();
    let spill_dir = dir.path().join("spill");
    fs::create_dir(&spill_dir).unwrap();
    let spill_dir = spill_dir.canonicalize().unwrap();
    let mut inbox = AgentInbox::new_in(
        address(),
        InboxConfig {
            max_in_memory_bytes: 0,
            ..InboxConfig::default()
        },
        &spill_dir,
    )
    .unwrap();
    let mut history = SqliteHistory::open(dir.path().join("history.sqlite")).unwrap();
    let sender = inbox.sender();
    for payload in ["commit", "claim then defer", "still queued"] {
        sender.send_input(payload).unwrap();
    }
    assert_eq!(spill_descriptors(&spill_dir).count(), 3);
    assert!(fs::read_dir(&spill_dir).unwrap().next().is_none());
    inbox
        .try_receive()
        .unwrap()
        .unwrap()
        .commit(&mut history)
        .unwrap();
    assert_eq!(spill_descriptors(&spill_dir).count(), 2);
    drop(inbox.try_receive().unwrap().unwrap());
    assert_eq!(spill_descriptors(&spill_dir).count(), 2);
    inbox.close();
    assert_eq!(spill_descriptors(&spill_dir).count(), 0);
    assert_eq!(sender.send_input("closed"), Err(InboxError::Closed));
}

#[cfg(target_os = "linux")]
#[test]
fn a_spill_read_failure_pauses_until_the_same_payload_can_be_read() {
    use std::io::Write;

    use agent_inbox::DeliveryFailureStage;

    let dir = tempfile::tempdir().unwrap();
    let spill_dir = dir.path().join("spill");
    fs::create_dir(&spill_dir).unwrap();
    let spill_dir = spill_dir.canonicalize().unwrap();
    let address = address();
    let mut history = SqliteHistory::open(dir.path().join("history.sqlite")).unwrap();
    let mut inbox = AgentInbox::new_in(
        address.clone(),
        InboxConfig {
            max_messages: 1,
            max_in_memory_bytes: 0,
            history_retry_delay: Duration::from_millis(1),
            ..InboxConfig::default()
        },
        &spill_dir,
    )
    .unwrap();
    let sender = inbox.sender();
    let payload = "水面🌊";
    let id = sender.send_input(payload).unwrap();

    // Reopen the anonymous test file so a short read can be induced and repaired.
    let descriptor = spill_descriptors(&spill_dir).next().unwrap();
    let mut file = fs::OpenOptions::new().write(true).open(descriptor).unwrap();
    file.set_len(0).unwrap();
    for _ in 0..4 {
        assert!(matches!(
            inbox.receive(),
            Err(InboxError::SpillRead(ErrorKind::UnexpectedEof))
        ));
    }
    assert!(matches!(
        inbox.try_receive(),
        Err(InboxError::DeliveryPaused)
    ));
    let failure = inbox.failed_delivery().unwrap();
    assert_eq!(failure.stage, DeliveryFailureStage::SpillRead);
    assert_eq!(failure.message_ids.as_ref(), &[id]);
    assert_eq!(sender.send_input(""), Err(InboxError::Full));
    assert!(history.read_after(&address, 0, 10).unwrap().is_empty());

    file.write_all(payload.as_bytes()).unwrap();
    drop(file);
    assert_eq!(inbox.retry_failed_delivery(), Ok(true));
    let delivery = inbox.try_receive().unwrap().unwrap();
    assert_eq!(delivery.messages()[0].id, id);
    assert_eq!(delivery.messages()[0].payload.as_ref(), payload);
    let committed = delivery.commit(&mut history).unwrap();
    assert_eq!(
        history.read_after(&address, 0, 10).unwrap()[0].message,
        committed[0]
    );
    assert_eq!(spill_descriptors(&spill_dir).count(), 0);
}

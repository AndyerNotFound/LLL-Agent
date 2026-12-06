//! Terminal delivery policy for tracked foreground delegations versus background work.
use lll_agent_loop::{
    AgentConfig, AgentRuntime, Message, ModelClient, ModelFailure, ModelFailureKind,
    Reply, TaskKind, TaskMode, TaskSpec, TaskState, ToolRegistry,
};
use serde_json::Value;
use std::sync::{mpsc, Arc};
use std::time::Duration;

struct NoModel;
impl ModelClient for NoModel {
    fn complete(&self, _: &[Message], _: &[Value], _: &AgentConfig) -> Result<Reply, ModelFailure> {
        Err(ModelFailure::new(ModelFailureKind::Fatal, "task notification test must not infer"))
    }
}

fn run_task(notify: bool) -> (AgentRuntime, String) {
    let runtime = AgentRuntime::new(AgentConfig::default(), Arc::new(NoModel), ToolRegistry::new());
    let (finished, done) = mpsc::channel();
    let uid = runtime.spawn_task("s", "p",
        TaskSpec::new(TaskKind::Background, TaskMode::Poll, "delivery fixture")
            .with_parent_notification(notify),
        move |task| {
            task.update(TaskState::Completed, "answer", None);
            finished.send(()).unwrap();
            Ok("must not overwrite the terminal result".into())
        },
    ).unwrap();
    done.recv_timeout(Duration::from_secs(3)).expect("worker published its terminal record");
    (runtime, uid)
}

#[test]
fn muted_terminal_is_queryable_without_duplicate_inbox_delivery() {
    let (runtime, uid) = run_task(false);
    let task = runtime.tasks().get(&uid).unwrap();
    assert_eq!(task.state, TaskState::Completed);
    assert_eq!(task.result, "answer");
    assert!(!task.notify_parent);
    assert_eq!(runtime.inbox().latest_for(&uid, "s", "p").unwrap().state, TaskState::Completed);
    assert!(runtime.inbox().pending_messages_for("s", "p").is_empty());
    runtime.cancel_task("s", "p", &uid, "already finished").unwrap();
    assert!(runtime.inbox().pending_messages_for("s", "p").is_empty());
}

#[test]
fn ordinary_background_task_still_delivers_exactly_once() {
    let (runtime, uid) = run_task(true);
    let messages = runtime.inbox().drain_messages_for("s", "p");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].uid, uid);
    assert!(messages[0].content.contains("answer"));
    assert!(runtime.inbox().drain_messages_for("s", "p").is_empty());
}

#[test]
fn old_task_records_default_to_notifying_the_parent() {
    let (runtime, uid) = run_task(false);
    let mut wire = serde_json::to_value(runtime.tasks().get(&uid).unwrap()).unwrap();
    wire.as_object_mut().unwrap().remove("notify_parent");
    let restored: lll_agent_loop::TaskRecord = serde_json::from_value(wire).unwrap();
    assert!(restored.notify_parent);
}

//! Integration coverage for the tool-call routing contract.
//!
//! These tests pin the three delivery shapes described in the module docs:
//! foreground results return inline, poll tasks expose a pull snapshot, and linear tasks
//! push progress updates. Both background shapes deliver exactly one ordinary message on
//! completion.
//!
//! The sub-agent case is the exception that proves the routing rule: the dispatch tool
//! itself is always inline, and the sub-agent's *execution* is a poll task whose only
//! outward signal is the same single ordinary completion message.

use lll_agent_loop::inbox::TaskStatusUpdate;
use lll_agent_loop::model::{FunctionCall, Message, ModelClient, ModelFailure, Reply, ToolCall};
use lll_agent_loop::subagent::SubAgentStatus;
use lll_agent_loop::task::{TaskKind, TaskMode, TaskState};
use lll_agent_loop::tool::{CancellationToken, ToolContext, ToolRegistry};
use lll_agent_loop::tool_loop::ToolLoop;
use lll_agent_loop::tools::{BackgroundTaskTool, DispatchSubAgentTool, EchoTool, InspectTool};
use lll_agent_loop::{AgentConfig, AgentRuntime, RunStatus};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Model that answers from a rule instead of a fixed script.
///
/// The background sub-agent runs on its own thread and shares this client, so a positional
/// script would race. Rules keyed on the conversation content stay deterministic.
struct RuleModel {
    seen_parent_dispatch: Mutex<bool>,
}

impl RuleModel {
    fn new() -> Self {
        Self {
            seen_parent_dispatch: Mutex::new(false),
        }
    }
}

impl ModelClient for RuleModel {
    fn complete(
        &self,
        messages: &[Message],
        _tools: &[Value],
        _config: &AgentConfig,
    ) -> Result<Reply, ModelFailure> {
        let delegated = messages.iter().any(|message| {
            message
                .content
                .as_deref()
                .unwrap_or_default()
                .contains("delegated sub-agent")
        });
        if delegated {
            return Ok(Reply {
                message: Message::assistant("child answer"),
                usage: Default::default(),
            });
        }
        let mut dispatched = self
            .seen_parent_dispatch
            .lock()
            .map_err(|_| ModelFailure::new(lll_agent_loop::ModelFailureKind::Fatal, "poisoned"))?;
        if !*dispatched {
            *dispatched = true;
            return Ok(Reply {
                message: Message::assistant_calls(
                    Some("delegating".into()),
                    vec![call(
                        "c1",
                        "dispatch_sub_agent",
                        // No `foreground`: the new interface defaults to background, and
                        // the old prompt/foreground pair is gone.
                        json!({"task": "say something", "name": "helper"}),
                    )],
                ),
                usage: Default::default(),
            });
        }
        Ok(Reply {
            message: Message::assistant("parent done"),
            usage: Default::default(),
        })
    }
}

fn call(id: &str, name: &str, args: Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        kind: "function".into(),
        function: FunctionCall {
            name: name.into(),
            arguments: serde_json::to_string(&args).unwrap(),
        },
    }
}

fn registry() -> ToolRegistry {
    let tools = ToolRegistry::new();
    tools.register(EchoTool);
    tools.register(BackgroundTaskTool);
    tools.register(InspectTool);
    tools.register(DispatchSubAgentTool);
    tools
}

fn context_for(runtime: &AgentRuntime) -> ToolContext {
    ToolContext {
        session_id: "session".into(),
        agent_id: "parent".into(),
        depth: 0,
        foreground: true,
        config: runtime.config().clone(),
        tasks: runtime.tasks().clone(),
        inbox: runtime.inbox().clone(),
        runtime: runtime.clone(),
        cancellation: CancellationToken::default(),
    }
}

fn wait_until(mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        thread::sleep(Duration::from_millis(5));
    }
    false
}

fn runtime_with_rule_model() -> AgentRuntime {
    AgentRuntime::new(
        AgentConfig::default(),
        Arc::new(RuleModel::new()),
        registry(),
    )
}

#[test]
fn foreground_tool_returns_inline_and_leaves_no_task_or_message() {
    let runtime = runtime_with_rule_model();
    let context = context_for(&runtime);
    let result = ToolLoop::execute_one(&context, &call("c1", "echo", json!({"text": "inline"})));

    assert!(!result.error);
    assert!(result.content.contains("inline"));
    assert!(result.task_uid.is_none());
    assert!(runtime.tasks().is_empty());
    assert_eq!(runtime.inbox().pending_message_count(), 0);
    assert_eq!(runtime.inbox().pending_status_count(), 0);
}

#[test]
fn poll_dispatch_returns_a_uid_and_keeps_a_replaceable_snapshot() {
    let runtime = runtime_with_rule_model();
    let context = context_for(&runtime);
    let result = ToolLoop::execute_one(
        &context,
        &call(
            "c1",
            "demo_background",
            json!({"label": "polled", "millis": 40, "mode": "poll"}),
        ),
    );

    let uid = result
        .task_uid
        .clone()
        .expect("background dispatch must return a task uid");
    assert!(result.content.contains(&uid));

    assert!(
        wait_until(|| runtime.tasks().get(&uid).is_some_and(|task| task.is_done())),
        "poll task must reach a terminal state"
    );

    let task = runtime.tasks().get(&uid).unwrap();
    assert_eq!(task.mode, TaskMode::Poll);
    assert_eq!(task.kind, TaskKind::Background);
    assert!(
        wait_until(|| runtime.inbox().pending_message_count() > 0),
        "completion must be queued as an ordinary message"
    );
    let snapshot = runtime
        .inbox()
        .latest_for(&uid, "session", "parent")
        .expect("poll tasks keep a pull snapshot");
    assert_eq!(snapshot.state, TaskState::Completed);
    assert_eq!(
        runtime
            .inbox()
            .drain_messages_for("session", "parent")
            .len(),
        1,
        "completion is exactly one ordinary message"
    );
    assert_eq!(runtime.inbox().pending_status_count(), 0);
}

#[test]
fn linear_dispatch_pushes_progress_and_never_keeps_a_snapshot() {
    let runtime = runtime_with_rule_model();
    let context = context_for(&runtime);
    let result = ToolLoop::execute_one(
        &context,
        &call(
            "c1",
            "demo_background",
            json!({"label": "linear", "millis": 60_000, "mode": "linear"}),
        ),
    );
    let uid = result.task_uid.clone().expect("task uid");

    assert!(
        wait_until(|| runtime
            .inbox()
            .pending_status_for(&uid, "session", "parent")
            > 0),
        "linear tasks must push in-flight progress"
    );
    assert!(
        runtime.inbox().latest(&uid).is_none(),
        "linear tasks must not expose a pull snapshot while running"
    );
    assert_eq!(
        runtime.inbox().pending_message_count(),
        0,
        "in-flight progress must not be queued as an ordinary message"
    );

    runtime
        .cancel_task("session", "parent", &uid, "test finished observing")
        .expect("cancel must succeed for the owning parent");

    assert!(
        wait_until(|| runtime.inbox().pending_message_count() > 0),
        "cancellation must be queued as an ordinary message"
    );
    assert_eq!(
        runtime.inbox().pending_status_count(),
        0,
        "terminal state supersedes queued progress"
    );
    let messages = runtime.inbox().drain_messages_for("session", "parent");
    assert_eq!(messages.len(), 1);
    assert!(messages[0].content.contains("cancelled"));
}

#[test]
fn identical_background_calls_collapse_into_one_task() {
    let runtime = runtime_with_rule_model();
    let context = context_for(&runtime);
    let args = json!({"label": "same", "millis": 800, "mode": "poll"});

    let first = ToolLoop::execute_one(&context, &call("c1", "demo_background", args.clone()));
    let second = ToolLoop::execute_one(&context, &call("c2", "demo_background", args));

    assert_eq!(first.task_uid, second.task_uid);
    assert!(
        second.content.contains("already dispatched"),
        "a reused dispatch must say so: {}",
        second.content
    );
    assert_eq!(runtime.tasks().of_session("session").len(), 1);

    let uid = first.task_uid.expect("task uid");
    runtime
        .cancel_task("session", "parent", &uid, "test finished")
        .expect("cancel must succeed");
}

#[test]
fn different_background_arguments_create_distinct_tasks() {
    let runtime = runtime_with_rule_model();
    let context = context_for(&runtime);

    let first = ToolLoop::execute_one(
        &context,
        &call("c1", "demo_background", json!({"label": "a", "millis": 30})),
    );
    let second = ToolLoop::execute_one(
        &context,
        &call("c2", "demo_background", json!({"label": "b", "millis": 30})),
    );

    assert_ne!(first.task_uid, second.task_uid);
    assert_eq!(runtime.tasks().of_session("session").len(), 2);
}

#[test]
fn background_subagent_is_a_poll_task() {
    let runtime = runtime_with_rule_model();
    let mut parent = runtime.new_loop("session", "parent", 0, true);

    let result = parent.run(Some("delegate this"));
    assert_eq!(result.status, RunStatus::Completed);

    let tasks = runtime.tasks().of_session("session");
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].kind, TaskKind::SubAgent);
    assert_eq!(
        tasks[0].mode,
        TaskMode::Poll,
        "sub-agents are poll tasks by definition"
    );

    let uid = tasks[0].uid.clone();
    assert!(
        wait_until(|| runtime.tasks().get(&uid).is_some_and(|task| task.is_done())),
        "sub-agent must finish"
    );

    // Delivery can land in one of two places depending on timing: still queued, or already
    // collected by a later parent step. Either way it must happen exactly once.
    let completion_in_prompt = |messages: &[lll_agent_loop::Message]| {
        messages
            .iter()
            .filter(|message| {
                message
                    .content
                    .as_deref()
                    .unwrap_or_default()
                    .contains("background task finished")
            })
            .count()
    };
    assert!(
        wait_until(|| {
            !runtime
                .inbox()
                .pending_messages_for("session", "parent")
                .is_empty()
                || completion_in_prompt(&result.messages) > 0
        }),
        "the sub-agent result must be delivered"
    );

    let queued = runtime.inbox().pending_messages_for("session", "parent");
    let consumed = completion_in_prompt(&result.messages);
    assert_eq!(
        queued.len() + consumed,
        1,
        "a sub-agent completion must be delivered exactly once"
    );
    let delivered_text = queued
        .first()
        .map(|message| message.content.clone())
        .unwrap_or_else(|| {
            result
                .messages
                .iter()
                .filter_map(|message| message.content.clone())
                .find(|text| text.contains("background task finished"))
                .unwrap_or_default()
        });
    assert!(delivered_text.contains("child answer"));
    assert!(
        delivered_text.contains("background task finished"),
        "the completion keeps the ordinary background header: {delivered_text}"
    );

    // The poll task record above is only the internal execution handle. The model keeps
    // the stable agent uid, and that is what the sub-agent protocol answers to.
    assert!(
        wait_until(|| runtime
            .query_subagents("session", "parent", None)
            .is_ok_and(|snapshots| snapshots.len() == 1
                && snapshots[0].status == SubAgentStatus::Completed)),
        "the dispatched sub-agent must become queryable and complete"
    );
    let mut snapshots = runtime
        .query_subagents("session", "parent", None)
        .expect("the parent may list its own direct children");
    let child = snapshots.remove(0);
    assert!(!child.uid.is_empty(), "the stable uid is never empty");
    assert!(
        child.task_uid.is_some(),
        "the snapshot exposes the internal execution handle of the round"
    );
    assert!(child.output.contains("child answer"));

    runtime.inbox().drain_messages_for("session", "parent");
    assert_eq!(runtime.inbox().pending_message_count(), 0);
}

#[test]
fn inspect_reads_a_poll_snapshot_without_consuming_it() {
    let runtime = runtime_with_rule_model();
    let context = context_for(&runtime);
    let record = runtime.tasks().create(
        TaskKind::Background,
        TaskMode::Poll,
        "session",
        "parent",
        "job",
    );
    runtime
        .inbox()
        .publish_snapshot(lll_agent_loop::TaskSnapshot {
            uid: record.uid.clone(),
            session_id: "session".into(),
            parent_agent_id: "parent".into(),
            kind: TaskKind::Background,
            mode: TaskMode::Poll,
            state: TaskState::Running,
            revision: 7,
            result: "partial".into(),
            error: None,
            label: "job".into(),
        });

    let first = ToolLoop::execute_one(
        &context,
        &call("q1", "inspect", json!({"task_uid": record.uid})),
    );
    let first: Value = serde_json::from_str(&first.content).expect("inspect answers in JSON");
    assert_eq!(first["kind"], json!("task"));
    assert_eq!(first["snapshot"]["revision"], json!(7));
    assert_eq!(first["snapshot"]["state"], json!("running"));
    assert_eq!(first["completed"], json!(false));

    let second = ToolLoop::execute_one(
        &context,
        &call("q2", "inspect", json!({"task_uid": record.uid})),
    );
    let second: Value = serde_json::from_str(&second.content).expect("inspect answers in JSON");
    assert_eq!(
        second["snapshot"]["revision"],
        json!(7),
        "poll snapshots must be readable repeatedly"
    );
}

#[test]
fn inspect_returns_and_consumes_linear_progress() {
    let runtime = runtime_with_rule_model();
    let context = context_for(&runtime);
    let record = runtime.tasks().create(
        TaskKind::Background,
        TaskMode::Linear,
        "session",
        "parent",
        "job",
    );
    for revision in 1..=2u64 {
        runtime.inbox().publish_status(
            TaskStatusUpdate {
                uid: record.uid.clone(),
                session_id: "session".into(),
                agent_id: "parent".into(),
                state: TaskState::Running,
                revision,
                note: Some(format!("step {revision}")),
                result: String::new(),
                error: None,
            },
            16,
        );
    }

    let first = ToolLoop::execute_one(
        &context,
        &call("q1", "inspect", json!({"task_uid": record.uid})),
    );
    let first: Value = serde_json::from_str(&first.content).expect("inspect answers in JSON");
    assert_eq!(first["progress"].as_array().map(Vec::len), Some(2));
    assert_eq!(first["progress"][1]["note"], json!("step 2"));
    assert_eq!(runtime.inbox().pending_status_count(), 0);

    let second = ToolLoop::execute_one(
        &context,
        &call("q2", "inspect", json!({"task_uid": record.uid})),
    );
    let second: Value = serde_json::from_str(&second.content).expect("inspect answers in JSON");
    assert!(
        second.get("progress").is_none(),
        "the linear feed is drained by the first read"
    );
}

#[test]
fn inspect_rejects_tasks_of_another_parent_agent() {
    let runtime = runtime_with_rule_model();
    let context = context_for(&runtime);
    let record = runtime.tasks().create(
        TaskKind::Background,
        TaskMode::Poll,
        "session",
        "someone-else",
        "job",
    );

    let result = ToolLoop::execute_one(
        &context,
        &call("q1", "inspect", json!({"task_uid": record.uid})),
    );
    assert!(result.error);
    assert!(result.content.contains("not accessible"));
}

#[test]
fn cancelling_a_task_emits_one_cancelled_message() {
    let runtime = runtime_with_rule_model();
    let context = context_for(&runtime);
    let result = ToolLoop::execute_one(
        &context,
        &call(
            "c1",
            "demo_background",
            json!({"label": "long", "millis": 5_000, "mode": "linear"}),
        ),
    );
    let uid = result.task_uid.clone().expect("task uid");
    assert!(wait_until(|| runtime
        .tasks()
        .get(&uid)
        .is_some_and(|task| task.state == TaskState::Running)));

    runtime
        .cancel_task("session", "parent", &uid, "user cancelled")
        .expect("cancel must succeed for the owning parent");

    let task = runtime.tasks().get(&uid).unwrap();
    assert_eq!(task.state, TaskState::Cancelled);
    assert!(
        wait_until(|| runtime.inbox().pending_message_count() > 0),
        "cancellation must be queued as an ordinary message"
    );
    let messages = runtime.inbox().drain_messages_for("session", "parent");
    assert_eq!(messages.len(), 1);
    assert!(messages[0].content.contains("cancelled"));
    assert!(runtime
        .cancel_task("other-session", "parent", &uid, "no")
        .is_err());
}

/// The selector is framework metadata: the tool must run on clean arguments, the
/// transcript must keep the complete result, and only the request view is narrowed.
#[test]
fn a_result_selector_narrows_the_request_view_and_never_reaches_the_tool() {
    struct Scripted(Mutex<usize>);
    impl ModelClient for Scripted {
        fn complete(
            &self,
            _: &[Message],
            _: &[Value],
            _: &AgentConfig,
        ) -> Result<Reply, ModelFailure> {
            let mut step = self.0.lock().unwrap();
            *step += 1;
            Ok(Reply {
                message: if *step == 1 {
                    Message::assistant_calls(
                        None,
                        vec![
                            call(
                                "c1",
                                "echo",
                                json!({
                                    "text": "private line one\nsecond line\nthird line",
                                    "result_selector": {"mode": "line_range", "start_line": 2, "end_line": 2}
                                }),
                            ),
                            // `inspect` rejects unknown fields, so a selector that leaked
                            // into the tool's arguments would be reported as `unknown field`.
                            call(
                                "c2",
                                "inspect",
                                json!({
                                    "task_uid": "missing-task",
                                    "result_selector": {"mode": "line_match", "field": "nothing"}
                                }),
                            ),
                        ],
                    )
                } else {
                    Message::assistant("done")
                },
                usage: Default::default(),
            })
        }
    }
    let runtime = AgentRuntime::new(
        AgentConfig::default(),
        Arc::new(Scripted(Mutex::new(0))),
        registry(),
    );
    let mut agent = runtime.new_loop("session", "parent", 0, true);
    assert_eq!(agent.run(Some("go")).status, RunStatus::Completed);

    let transcript = agent.messages().to_vec();
    let stored = transcript
        .iter()
        .find(|message| message.tool_call_id.as_deref() == Some("c1"))
        .unwrap();
    assert_eq!(
        stored.text(),
        "OK: private line one\nsecond line\nthird line",
        "the transcript keeps the complete result"
    );
    let failed = transcript
        .iter()
        .find(|message| message.tool_call_id.as_deref() == Some("c2"))
        .unwrap();
    assert!(failed.text().starts_with("ERROR:"), "{}", failed.text());
    assert!(
        !failed.text().contains("unknown field"),
        "the selector must be stripped before the tool validates its arguments: {}",
        failed.text()
    );

    for detail in [
        lll_agent_loop::ToolDetail::Full,
        lll_agent_loop::ToolDetail::ErrorsOnly,
    ] {
        let projected = lll_agent_loop::tool_detail::sanitize_messages(&transcript, detail);
        let selected = projected
            .iter()
            .find(|message| message.tool_call_id.as_deref() == Some("c1"))
            .unwrap();
        // 比較解析後的 content：外層是 JSON，逐字比對換行只會比到跳脫形式
        let view: serde_json::Value =
            serde_json::from_str(selected.text().strip_prefix("OK: ").unwrap()).unwrap();
        assert_eq!(view["content"], "2: second line\n");
        assert!(!selected.text().contains("private line one"));
        assert!(!selected.text().contains("third line"));
        assert_eq!(
            projected
                .iter()
                .find(|message| message.tool_call_id.as_deref() == Some("c2"))
                .unwrap()
                .text(),
            failed.text(),
            "a failed call keeps its error even though it asked for a selection"
        );
    }

    // Host tools receive the selector outside their arguments so the host can answer
    // with the unfiltered result for the requesting side to narrow.
    let selector = json!({"mode": "line_range", "start_line": 2, "end_line": 2});
    let wire = serde_json::to_value(ToolCall {
        id: "c3".into(),
        kind: "function".into(),
        function: FunctionCall {
            name: "read_file".into(),
            arguments: json!({"path": "notes.md", "result_selector": selector}).to_string(),
        },
    })
    .unwrap();
    let restored: ToolCall = serde_json::from_value(wire).unwrap();
    assert_eq!(restored.result_selector(), Some(selector));
    assert_eq!(
        restored.parsed_arguments().unwrap(),
        json!({"path": "notes.md"})
    );
}

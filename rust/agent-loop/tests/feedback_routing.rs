//! Integration coverage for feedback delivery at model step boundaries.

use lll_agent_loop::model::FunctionCall;
use lll_agent_loop::tools::EchoTool;
use lll_agent_loop::{
    AgentConfig, AgentRuntime, FeedbackSpec, Message, ModelClient, ModelFailure, Reply, Role,
    RunStatus, TaskKind, TaskMode, TaskSnapshot, TaskState, TaskStatusUpdate, Tool, ToolCall,
    ToolContext, ToolRegistry, ToolResult, ToolSchema,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

struct RecordingModel {
    replies: Mutex<VecDeque<Message>>,
    prompts: Mutex<Vec<Vec<Message>>>,
}

impl RecordingModel {
    fn new(replies: impl IntoIterator<Item = Message>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().collect()),
            prompts: Mutex::default(),
        }
    }
}

impl ModelClient for RecordingModel {
    fn complete(
        &self,
        messages: &[Message],
        _: &[Value],
        _: &AgentConfig,
    ) -> Result<Reply, ModelFailure> {
        self.prompts.lock().unwrap().push(messages.to_vec());
        Ok(Reply {
            message: self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .expect("script exhausted"),
            usage: Default::default(),
        })
    }
}

fn runtime(model: Arc<RecordingModel>, tools: ToolRegistry) -> AgentRuntime {
    AgentRuntime::new(
        AgentConfig {
            max_retries: 0,
            tool_timeout_millis: 0,
            ..AgentConfig::default()
        },
        model,
        tools,
    )
}

fn observations(messages: &[Message]) -> Vec<Value> {
    messages
        .iter()
        .filter_map(|message| {
            let envelope: Value = serde_json::from_str(message.content.as_deref()?).ok()?;
            let event = envelope.get("feedback")?;
            assert_eq!(message.role, Role::User);
            assert!(message.tool_call_id.is_none());
            Some(event.clone())
        })
        .collect()
}

#[test]
fn idle_loop_adds_only_released_observations_on_explicit_resume() {
    let model = Arc::new(RecordingModel::new(
        (0..4).map(|_| Message::assistant("ack")),
    ));
    let runtime = runtime(model.clone(), ToolRegistry::new());
    let mut agent = runtime.new_loop("session-a", "agent-a", 0, true);
    let feedback = runtime.feedback();
    let selected = feedback
        .schedule(
            10,
            FeedbackSpec::new("session-a", "agent-a", "fixture", json!({"value": 2}))
                .with_correlation_id("reference-a"),
        )
        .unwrap();
    let held = feedback
        .schedule(
            5,
            FeedbackSpec::new("session-a", "agent-a", "fixture", json!(1)),
        )
        .unwrap();

    assert_eq!(
        agent.run(Some("initial request")).status,
        RunStatus::Completed
    );
    assert_eq!(feedback.now(), 0);
    assert!(feedback.ready_for("session-a", "agent-a").is_empty());
    feedback.advance_to(10).unwrap();
    assert_eq!(model.prompts.lock().unwrap().len(), 1);

    assert_eq!(agent.run(None).status, RunStatus::Completed);
    assert_eq!(feedback.ready_for("session-a", "agent-a").len(), 2);
    assert_eq!(feedback.release_for("session-a", "agent-a", &[selected]), 1);
    assert_eq!(model.prompts.lock().unwrap().len(), 2);
    assert_eq!(agent.run(None).status, RunStatus::Completed);
    assert_eq!(feedback.release_for("session-a", "agent-a", &[selected]), 0);
    assert_eq!(agent.run(None).status, RunStatus::Completed);

    let prompts = model.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 4);
    assert!(observations(&prompts[0]).is_empty());
    assert!(observations(&prompts[1]).is_empty());
    let expected = [json!({
        "id": selected,
        "due_at": 10,
        "session_id": "session-a",
        "agent_id": "agent-a",
        "source": "fixture",
        "correlation_id": "reference-a",
        "payload": {"value": 2}
    })];
    assert_eq!(observations(&prompts[2]), expected);
    assert_eq!(observations(&prompts[3]), expected);
    let remaining = feedback.ready_for("session-a", "agent-a");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, held);
}

#[test]
fn released_feedback_is_isolated_by_both_session_and_agent() {
    let model = Arc::new(RecordingModel::new(
        (0..3).map(|_| Message::assistant("ack")),
    ));
    let runtime = runtime(model.clone(), ToolRegistry::new());
    let feedback = runtime.feedback();
    feedback.advance_to(7).unwrap();
    let routes = [
        ("session-a", "agent-a"),
        ("session-a", "agent-b"),
        ("session-b", "agent-a"),
    ];
    let ids: Vec<_> = routes
        .iter()
        .map(|&(session, agent)| {
            feedback
                .publish(FeedbackSpec::new(session, agent, "fixture", json!([1, 2])))
                .unwrap()
        })
        .collect();
    for ((session, agent), id) in routes.into_iter().zip(&ids) {
        let ready = feedback.ready_for(session, agent);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].id, *id);
        assert_eq!(feedback.release_for(session, agent, &ids), 1);
    }
    for (session, agent) in routes {
        assert_eq!(
            runtime.new_loop(session, agent, 0, true).run(None).status,
            RunStatus::Completed
        );
    }

    let prompts = model.prompts.lock().unwrap();
    assert_eq!(prompts.len(), routes.len());
    for ((prompt, (session, agent)), id) in prompts.iter().zip(routes).zip(ids) {
        assert_eq!(
            observations(prompt),
            [json!({
                "id": id,
                "due_at": 7,
                "session_id": session,
                "agent_id": agent,
                "source": "fixture",
                "payload": [1, 2]
            })],
        );
    }
}

struct PublishFeedbackTool;

impl Tool for PublishFeedbackTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "publish_fixture_feedback".into(),
            description: "Publish and release an in-memory fixture event".into(),
            parameters: json!({"type": "object", "properties": {}}),
        }
    }

    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let feedback = context.runtime.feedback();
        let id = feedback
            .publish(
                FeedbackSpec::new(
                    context.session_id.clone(),
                    context.agent_id.clone(),
                    "fixture-tool",
                    json!({"state": "available"}),
                )
                .with_correlation_id(call.id.clone()),
            )
            .map_err(|error| error.to_string())?;
        assert_eq!(
            feedback.release_for(&context.session_id, &context.agent_id, &[id]),
            1
        );
        Ok(ToolResult::ok(call, "fixture event released"))
    }
}

fn tool_call(id: &str, name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        kind: "function".into(),
        function: FunctionCall {
            name: name.into(),
            arguments: arguments.to_string(),
        },
    }
}

#[test]
fn feedback_follows_the_complete_foreground_tool_batch() {
    let model = Arc::new(RecordingModel::new([
        Message::assistant_calls(
            None,
            vec![
                tool_call("call-feedback", "publish_fixture_feedback", json!({})),
                tool_call("call-echo", "echo", json!({"text": "inline fixture"})),
            ],
        ),
        Message::assistant("ack"),
    ]));
    let tools = ToolRegistry::new();
    tools.register(PublishFeedbackTool);
    tools.register(EchoTool);
    let runtime = runtime(model.clone(), tools);
    runtime.feedback().advance_to(12).unwrap();
    let mut agent = runtime.new_loop("session-a", "agent-a", 0, true);

    let result = agent.run(Some("use the fixture tools"));
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.steps, 2);
    let prompts = model.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert!(observations(&prompts[0]).is_empty());
    let prompt = &prompts[1];
    assert_eq!(prompt.len(), 5);
    assert_eq!(prompt[1].role, Role::Assistant);
    assert_eq!(prompt[1].tool_calls.len(), 2);
    for (index, call) in prompt[1].tool_calls.iter().enumerate() {
        let result = &prompt[index + 2];
        assert_eq!(result.role, Role::Tool);
        assert_eq!(result.tool_call_id.as_deref(), Some(call.id.as_str()));
        assert_eq!(result.name.as_deref(), Some(call.function.name.as_str()));
        assert!(result.content.as_deref().unwrap().starts_with("OK: "));
    }
    assert_eq!(
        observations(&prompt[4..]),
        [json!({
            "id": 1,
            "due_at": 12,
            "session_id": "session-a",
            "agent_id": "agent-a",
            "source": "fixture-tool",
            "correlation_id": "call-feedback",
            "payload": {"state": "available"}
        })],
    );
    assert!(runtime.tasks().is_empty());
}

#[test]
fn released_feedback_coexists_with_task_inbox() {
    let model = Arc::new(RecordingModel::new([Message::assistant("ack")]));
    let runtime = runtime(model.clone(), ToolRegistry::new());
    let inbox = runtime.inbox();
    let snapshot = TaskSnapshot {
        uid: "poll-fixture".into(),
        session_id: "session-a".into(),
        parent_agent_id: "agent-a".into(),
        kind: TaskKind::Background,
        mode: TaskMode::Poll,
        state: TaskState::Running,
        revision: 1,
        result: "partial fixture".into(),
        error: None,
        label: "poll fixture".into(),
    };
    assert!(inbox.publish_snapshot(snapshot.clone()));
    assert!(inbox.publish_terminal(TaskSnapshot {
        uid: "terminal-fixture".into(),
        state: TaskState::Completed,
        result: "terminal fixture".into(),
        ..snapshot
    }));
    assert!(inbox.publish_status(
        TaskStatusUpdate {
            uid: "linear-fixture".into(),
            session_id: "session-a".into(),
            agent_id: "agent-a".into(),
            state: TaskState::Running,
            revision: 1,
            note: Some("fixture progress".into()),
            result: String::new(),
            error: None,
        },
        4,
    ));
    let feedback = runtime.feedback();
    let id = feedback
        .publish(FeedbackSpec::new(
            "session-a",
            "agent-a",
            "fixture",
            Value::Null,
        ))
        .unwrap();
    assert_eq!(feedback.release_for("session-a", "agent-a", &[id]), 1);

    let mut agent = runtime.new_loop("session-a", "agent-a", 0, true);
    assert_eq!(agent.run(None).status, RunStatus::Completed);
    let prompts = model.prompts.lock().unwrap();
    let prompt = &prompts[0];
    assert_eq!(prompt.len(), 3);
    for (message, expected) in prompt.iter().zip(["fixture progress", "terminal fixture"]) {
        assert_eq!(message.role, Role::System);
        assert!(message.content.as_deref().unwrap().contains(expected));
    }
    assert_eq!(observations(&prompt[2..])[0]["id"], json!(id));
    assert_eq!(inbox.pending_message_count(), 0);
    assert_eq!(inbox.pending_status_count(), 0);
    assert_eq!(
        inbox.latest("poll-fixture").unwrap().result,
        "partial fixture"
    );
    assert!(runtime.tasks().is_empty());
}

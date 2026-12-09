//! Integration coverage for feedback delivery at model step boundaries.
//!
//! Every fixture is in memory: a scripted model, the echo tool, and a virtual clock. Each
//! test pins one observable contract, from a host-side signal through rule evaluation to the
//! observation a model prompt actually receives.

use lll_agent_loop::context_compactor::ContextCompactor;
use lll_agent_loop::model::FunctionCall;
use lll_agent_loop::tools::EchoTool;
use lll_agent_loop::{
    AgentConfig, AgentRuntime, FeedbackAction, FeedbackDelivery, FeedbackSignal, FeedbackSpec,
    Message, ModelClient, ModelFailure, ModelFailureKind, Reply, Role, RunStatus, TaskKind,
    TaskMode, TaskSnapshot, TaskState, TaskStatusUpdate, Tool, ToolCall, ToolContext, ToolRegistry,
    ToolResult, ToolSchema,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

struct RecordingModel {
    replies: Mutex<VecDeque<Result<Message, ModelFailure>>>,
    prompts: Mutex<Vec<Vec<Message>>>,
}

impl RecordingModel {
    fn new(replies: impl IntoIterator<Item = Message>) -> Self {
        Self::scripted(replies.into_iter().map(Ok))
    }

    fn scripted(replies: impl IntoIterator<Item = Result<Message, ModelFailure>>) -> Self {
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
                .expect("script exhausted")?,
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
    agent.set_system_prompt("host prompt");
    assert_eq!(
        agent.run(Some("ordinary input")).status,
        RunStatus::Completed
    );
    let prompts = model.prompts.lock().unwrap();
    let prompt = &prompts[0];
    assert_eq!(prompt.len(), 5);
    assert_eq!(prompt[0].role, Role::System);
    assert_eq!(prompt[0].content.as_deref(), Some("host prompt"));
    assert_eq!(observations(&prompt[1..2])[0]["id"], json!(id));
    assert_eq!(prompt[2].role, Role::User);
    assert_eq!(prompt[2].content.as_deref(), Some("ordinary input"));
    let progress = &prompt[3];
    assert_eq!(progress.role, Role::System);
    let progress_text = progress.content.as_deref().unwrap();
    assert!(progress_text.contains("uid=linear-fixture"));
    assert!(progress_text.contains("status=running"));
    assert!(!progress_text.contains("fixture progress"));

    let terminal = &prompt[4];
    assert_eq!(terminal.role, Role::System);
    let terminal_text = terminal.content.as_deref().unwrap();
    assert!(terminal_text.contains("task_uid=terminal-fixture"));
    assert!(terminal_text.contains("status=completed"));
    assert!(!terminal_text.contains("terminal fixture"));
    assert_eq!(inbox.pending_message_count(), 0);
    assert_eq!(inbox.pending_status_count(), 0);
    assert_eq!(
        inbox.latest("poll-fixture").unwrap().result,
        "partial fixture"
    );
    assert!(runtime.tasks().is_empty());
}

#[test]
fn clock_device_and_notification_rules_deliver_through_the_same_inbox() {
    let model = Arc::new(RecordingModel::new([Message::assistant("ack")]));
    let runtime = runtime(model.clone(), ToolRegistry::new());
    let feedback = runtime.feedback();
    feedback.register_rule("host-signals", |signal| {
        let (source, payload, delivery) = match signal {
            FeedbackSignal::ClockAdvanced { previous, current } if signal.crosses_tick(10) => {
                ("clock", json!([previous, current]), FeedbackDelivery::Inbox)
            }
            FeedbackSignal::DeviceChange {
                key,
                previous,
                current,
            } if key == "battery"
                && previous
                    .as_ref()
                    .and_then(Value::as_u64)
                    .is_some_and(|reading| reading >= 20)
                && current.as_u64().is_some_and(|reading| reading < 20) =>
            {
                (
                    "battery",
                    json!({"old": previous, "new": current}),
                    FeedbackDelivery::Inbox,
                )
            }
            FeedbackSignal::Notification { topic, payload } if topic == "alarm" => {
                ("alarm", payload.clone(), FeedbackDelivery::Interrupt)
            }
            _ => return Vec::new(),
        };
        vec![FeedbackAction::new(
            FeedbackSpec::new("session-a", "agent-a", source, payload),
            delivery,
        )]
    });

    feedback.advance_to(4).unwrap();
    feedback.advance_to(30).unwrap();
    feedback.advance_to(30).unwrap();
    assert_eq!(
        runtime
            .inbox()
            .pending_feedback_for("session-a", "agent-a")
            .len(),
        1
    );
    let battery = feedback
        .signal(FeedbackSignal::DeviceChange {
            key: "battery".into(),
            previous: Some(json!(42)),
            current: json!(12),
        })
        .unwrap();
    let alarm = feedback
        .signal(FeedbackSignal::Notification {
            topic: "alarm".into(),
            payload: json!({"code": "fixture"}),
        })
        .unwrap();

    let queued = runtime.inbox().pending_feedback_for("session-a", "agent-a");
    assert_eq!(queued.len(), 3);
    assert_eq!(queued[0].id, alarm[0]);
    assert_eq!(queued[0].spec.payload, json!({"code": "fixture"}));
    assert_eq!(queued[1].spec.source, "clock");
    assert_eq!(queued[1].spec.payload, json!([4, 30]));
    assert_eq!(queued[2].id, battery[0]);
    assert_eq!(queued[2].spec.payload, json!({"old": 42, "new": 12}));
    assert!(queued.iter().all(|event| event.due_at == 30));
    assert!(model.prompts.lock().unwrap().is_empty());

    let mut agent = runtime.new_loop("session-a", "agent-a", 0, true);
    assert_eq!(agent.run(None).status, RunStatus::Completed);
    assert_eq!(
        json!(observations(&model.prompts.lock().unwrap()[0])),
        json!(queued)
    );
    assert!(runtime
        .inbox()
        .pending_feedback_for("session-a", "agent-a")
        .is_empty());
}

#[test]
fn context_threshold_is_sampled_before_compaction_and_does_not_repeat() {
    const THRESHOLD: usize = 370;
    let model = Arc::new(RecordingModel::new([
        Message::assistant_calls(
            None,
            vec![tool_call(
                "call-echo",
                "echo",
                json!({"text": "e".repeat(400)}),
            )],
        ),
        Message::assistant("ack"),
        Message::assistant("ack"),
    ]));
    let tools = ToolRegistry::new();
    tools.register(EchoTool);
    let runtime = AgentRuntime::new(
        AgentConfig {
            context_token_limit: 320,
            keep_recent_messages: 1,
            tool_timeout_millis: 0,
            ..AgentConfig::default()
        },
        model.clone(),
        tools,
    );
    let samples = Arc::new(Mutex::new(Vec::new()));
    let recorded = samples.clone();
    runtime
        .feedback()
        .register_rule("context-growth", move |signal| {
            let FeedbackSignal::ContextLength {
                session_id,
                agent_id,
                previous,
                current,
            } = signal
            else {
                return Vec::new();
            };
            recorded.lock().unwrap().push((*previous, *current));
            if signal.crosses_context(THRESHOLD) {
                vec![FeedbackAction::new(
                    FeedbackSpec::new(
                        session_id.clone(),
                        agent_id.clone(),
                        "context-growth",
                        json!([previous, current]),
                    ),
                    FeedbackDelivery::Inbox,
                )]
            } else {
                Vec::new()
            }
        });

    let mut agent = runtime.new_loop("session-a", "agent-a", 0, true);
    let first = agent.run(Some(&"u".repeat(1000)));
    assert_eq!(first.status, RunStatus::Completed);
    assert!(ContextCompactor::estimate_tokens(&first.messages) < THRESHOLD);
    assert_eq!(agent.run(None).status, RunStatus::Completed);
    let samples = samples.lock().unwrap();
    let hits: Vec<_> = samples
        .iter()
        .copied()
        .filter(|&(old, new)| old < THRESHOLD && THRESHOLD <= new)
        .collect();
    assert_eq!(hits.len(), 1, "samples: {samples:?}");
    assert!(samples.iter().all(|(old, new)| old != new));
    let prompts = model.prompts.lock().unwrap();
    assert!(observations(&prompts[0]).is_empty());
    let event = &observations(&prompts[1])[0];
    assert_eq!(event["source"], "context-growth");
    assert_eq!(event["payload"], json!([hits[0].0, hits[0].1]));
    assert_eq!(observations(agent.messages()).len(), 1);
    assert!(runtime
        .inbox()
        .pending_feedback_for("session-a", "agent-a")
        .is_empty());
}

#[test]
fn priority_batches_fit_whole_and_ordinary_input_is_delivered_after_feedback() {
    let model = Arc::new(RecordingModel::new(
        (0..5).map(|_| Message::assistant("ack")),
    ));
    let runtime = AgentRuntime::new(
        AgentConfig {
            context_token_limit: 115,
            ..AgentConfig::default()
        },
        model.clone(),
        ToolRegistry::new(),
    );
    let feedback = runtime.feedback();
    let payload = json!("e".repeat(280));
    let spec = || FeedbackSpec::new("session-a", "agent-a", "fixture", payload.clone());
    let queued = feedback.schedule(2, spec()).unwrap();
    let later = feedback.schedule(12, spec()).unwrap();
    let earlier = feedback.schedule(4, spec()).unwrap();
    let same_tick = feedback.schedule(4, spec()).unwrap();
    feedback.advance_to(12).unwrap();
    assert_eq!(feedback.release_for("session-a", "agent-a", &[queued]), 1);
    assert_eq!(
        feedback.release_for_with_delivery(
            "session-a",
            "agent-a",
            &[later, same_tick, earlier],
            FeedbackDelivery::Interrupt,
        ),
        3
    );

    let mut agent = runtime.new_loop("session-a", "agent-a", 0, true);
    agent.set_system_prompt("policy");
    let user = "u".repeat(124);
    let result = agent.run(Some(&user));
    assert_eq!(result.status, RunStatus::Completed);
    let prompts = model.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 5);
    for (prompt, id) in prompts.iter().zip([earlier, same_tick, later, queued]) {
        let events = observations(prompt);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["id"], id);
        assert_eq!(events[0]["payload"], payload);
        assert!(!prompt
            .iter()
            .any(|message| message.content.as_deref() == Some(user.as_str())));
    }
    for prompt in prompts.iter() {
        assert_eq!(prompt[0].content.as_deref(), Some("policy"));
        assert!(ContextCompactor::estimate_tokens(prompt) <= runtime.config().context_token_limit);
    }
    assert_eq!(
        prompts[4].last().unwrap().content.as_deref(),
        Some(user.as_str())
    );
    assert_eq!(observations(&result.messages).len(), 4);
    assert_eq!(
        result
            .messages
            .iter()
            .filter(|m| m.content.as_deref() == Some(user.as_str()))
            .count(),
        1
    );
}

#[test]
fn oversized_feedback_remains_queued_until_host_discards_it() {
    let model = Arc::new(RecordingModel::new([Message::assistant("ack")]));
    let runtime = AgentRuntime::new(
        AgentConfig {
            context_token_limit: 128,
            ..AgentConfig::default()
        },
        model.clone(),
        ToolRegistry::new(),
    );
    let feedback = runtime.feedback();
    let large = feedback
        .deliver(FeedbackAction::new(
            FeedbackSpec::new("session-a", "agent-a", "large", json!("e".repeat(2048))),
            FeedbackDelivery::Interrupt,
        ))
        .unwrap();
    let small = feedback
        .deliver(FeedbackAction::new(
            FeedbackSpec::new("session-a", "agent-a", "small", Value::Null),
            FeedbackDelivery::Inbox,
        ))
        .unwrap();

    let mut agent = runtime.new_loop("session-a", "agent-a", 0, true);
    let result = agent.run(Some("keep this request"));
    assert_eq!(result.status, RunStatus::Error);
    assert!(result.error.unwrap().contains(&format!("feedback {large}")));
    assert!(model.prompts.lock().unwrap().is_empty());
    assert_eq!(
        runtime
            .inbox()
            .pending_feedback_for("session-a", "agent-a")
            .len(),
        2
    );
    assert!(runtime
        .inbox()
        .discard_feedback_for("session-a", "agent-a", large));

    let resumed = agent.run(None);
    assert_eq!(resumed.status, RunStatus::Completed);
    assert_eq!(observations(&resumed.messages)[0]["id"], small);
    assert_eq!(
        resumed.messages[1].content.as_deref(),
        Some("keep this request")
    );
    assert!(runtime
        .inbox()
        .pending_feedback_for("session-a", "agent-a")
        .is_empty());
}

#[test]
fn provider_overflow_keeps_whole_feedback_and_failed_attempts_leave_it_queued() {
    let overflow = || {
        Err(ModelFailure::new(
            ModelFailureKind::ContextOverflow,
            "fixture overflow",
        ))
    };
    let model = Arc::new(RecordingModel::scripted([
        overflow(),
        Err(ModelFailure::new(
            ModelFailureKind::Fatal,
            "fixture failure",
        )),
        overflow(),
        Ok(Message::assistant("feedback accepted")),
        Ok(Message::assistant("request accepted")),
    ]));
    let runtime = runtime(model.clone(), ToolRegistry::new());
    let id = runtime
        .feedback()
        .deliver(FeedbackAction::new(
            FeedbackSpec::new(
                "session-a",
                "agent-a",
                "fixture",
                json!({"whole": "observation"}),
            ),
            FeedbackDelivery::Inbox,
        ))
        .unwrap();
    let mut agent = runtime.new_loop("session-a", "agent-a", 0, true);
    agent.set_system_prompt("policy");
    let failed = agent.run(Some("user request"));
    assert_eq!(failed.status, RunStatus::Error);
    assert_eq!(failed.messages.len(), 1);
    assert_eq!(
        runtime.inbox().pending_feedback_for("session-a", "agent-a")[0].id,
        id
    );

    let resumed = agent.run(None);
    assert_eq!(resumed.status, RunStatus::Completed);
    assert_eq!(resumed.output, "request accepted");
    let prompts = model.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 5);
    for (index, prompt) in prompts[..4].iter().enumerate() {
        let events = observations(prompt);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["id"], id);
        assert_eq!(events[0]["payload"], json!({"whole": "observation"}));
        assert_eq!(prompt[0].content.as_deref(), Some("policy"));
        assert_eq!(
            prompt
                .iter()
                .any(|m| m.content.as_deref() == Some("user request")),
            index % 2 == 0
        );
    }
    assert_eq!(
        prompts[4].last().unwrap().content.as_deref(),
        Some("user request")
    );
    assert_eq!(observations(&resumed.messages).len(), 1);
    assert!(runtime
        .inbox()
        .pending_feedback_for("session-a", "agent-a")
        .is_empty());
}

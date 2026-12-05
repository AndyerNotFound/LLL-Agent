//! Preemption contracts using in-memory models and tools.

use lll_agent_loop::model::FunctionCall;
use lll_agent_loop::{
    AgentConfig, AgentRuntime, FeedbackAction, FeedbackDelivery, FeedbackSpec, Message,
    ModelClient, ModelCompletion, ModelContext, ModelFailure, Reply, Role, RunStatus,
    RunStreamEvent, Tool, ToolCall, ToolContext, ToolRegistry, ToolResult, ToolSchema,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const SESSION: &str = "session";
const AGENT: &str = "agent";

fn action(source: &str, delivery: FeedbackDelivery) -> FeedbackAction {
    FeedbackAction::new(
        FeedbackSpec::new(SESSION, AGENT, source, json!({"fixture": true})),
        delivery,
    )
}

fn observation_sources(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|message| {
            let envelope: Value = serde_json::from_str(message.content.as_deref()?).ok()?;
            let source = envelope.get("feedback")?.get("source")?.as_str()?;
            assert_eq!(message.role, Role::User);
            Some(source.to_owned())
        })
        .collect()
}

fn call(id: &str, name: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        kind: "function".into(),
        function: FunctionCall {
            name: name.into(),
            arguments: "{}".into(),
        },
    }
}

fn config() -> AgentConfig {
    AgentConfig {
        tool_timeout_millis: 0,
        max_tool_parallelism: 1,
        max_retries: 0,
        ..AgentConfig::default()
    }
}

struct CountCalls(Arc<AtomicUsize>);

impl Tool for CountCalls {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "count".into(),
            description: "Count fixture tool calls".into(),
            parameters: json!({"type": "object"}),
        }
    }

    fn execute(&self, _: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(ToolResult::ok(call, "counted"))
    }
}

#[derive(Default)]
struct StreamingModel {
    prompts: Mutex<Vec<Vec<Message>>>,
    cancelled: AtomicBool,
    offer_tool: bool,
}

impl ModelClient for StreamingModel {
    fn complete(&self, _: &[Message], _: &[Value], _: &AgentConfig) -> Result<Reply, ModelFailure> {
        panic!("fixture requires the streaming entry point")
    }

    fn complete_with_deltas(
        &self,
        messages: &[Message],
        _: &[Value],
        _: &AgentConfig,
        context: &ModelContext<'_>,
        on_delta: &mut dyn FnMut(&str) -> std::io::Result<()>,
    ) -> Result<ModelCompletion, ModelFailure> {
        let first = {
            let mut prompts = self.prompts.lock().unwrap();
            prompts.push(messages.to_vec());
            prompts.len() == 1
        };
        let text = if first { "first answer" } else { "replacement" };
        on_delta(text).map_err(|_| ModelFailure::delta_sink())?;
        if first {
            let cancelled = context.cancellation.is_cancelled();
            self.cancelled.store(cancelled, Ordering::Relaxed);
            if cancelled {
                assert!(on_delta("late text").is_err());
            }
        }
        // Deliberately return a successful reply even after the attempt was cancelled.
        let message = if first && self.offer_tool {
            Message::assistant_calls(Some(text.into()), vec![call("stale", "count")])
        } else {
            Message::assistant(text)
        };
        Ok(ModelCompletion {
            reply: Reply {
                message,
                usage: Default::default(),
            },
            retries: 0,
        })
    }
}

#[test]
fn preempted_model_draft_and_tool_calls_are_rejected_at_commit() {
    let model = Arc::new(StreamingModel {
        offer_tool: true,
        ..StreamingModel::default()
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let tools = ToolRegistry::new();
    tools.register(CountCalls(calls.clone()));
    let runtime = AgentRuntime::new(config(), model.clone(), tools);
    runtime
        .feedback()
        .deliver(action("already reserved", FeedbackDelivery::Inbox))
        .unwrap();
    let mut agent = runtime.new_loop(SESSION, AGENT, 0, true);
    let mut events = Vec::new();
    let result = agent.run_with_events(Some("request"), &mut |event| {
        match event {
            RunStreamEvent::Delta { turn_id, text } => {
                events.push((turn_id, Some(text.to_owned())));
                if text == "first answer" {
                    runtime
                        .feedback()
                        .deliver(action("urgent", FeedbackDelivery::Interrupt))
                        .unwrap();
                }
            }
            RunStreamEvent::Interrupted { turn_id } => events.push((turn_id, None)),
        }
        Ok(())
    });

    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.output, "replacement");
    assert_eq!(result.steps, 1);
    assert!(model.cancelled.load(Ordering::Relaxed));
    assert!(!agent.is_aborted());
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let [(draft_id, Some(draft)), (interrupt_id, None), (replacement_id, Some(replacement))] =
        events.as_slice()
    else {
        panic!("unexpected events: {events:?}");
    };
    assert_eq!(draft, "first answer");
    assert_eq!(draft_id, interrupt_id);
    assert_ne!(draft_id, replacement_id);
    assert_eq!(replacement, "replacement");
    let prompts = model.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert_eq!(observation_sources(&prompts[0]), ["already reserved"]);
    assert_eq!(
        observation_sources(&prompts[1]),
        ["urgent", "already reserved"]
    );
    assert_eq!(
        observation_sources(&result.messages),
        ["urgent", "already reserved"]
    );
    assert_eq!(
        result
            .messages
            .iter()
            .filter(|m| m.content.as_deref() == Some("request"))
            .count(),
        1
    );
    assert!(result
        .messages
        .iter()
        .all(|m| m.tool_calls.is_empty() && m.role != Role::Tool));
    assert!(result
        .messages
        .iter()
        .all(|m| m.content.as_deref() != Some("first answer")));
    assert!(runtime
        .inbox()
        .pending_feedback_for(SESSION, AGENT)
        .is_empty());
}

#[test]
fn inbox_feedback_during_inference_waits_for_the_next_step() {
    let model = Arc::new(StreamingModel::default());
    let runtime = AgentRuntime::new(config(), model.clone(), ToolRegistry::new());
    let mut agent = runtime.new_loop(SESSION, AGENT, 0, true);
    let first = agent.run_with_events(Some("request"), &mut |event| {
        assert!(matches!(event, RunStreamEvent::Delta { .. }));
        runtime
            .feedback()
            .deliver(action("queued", FeedbackDelivery::Inbox))
            .unwrap();
        Ok(())
    });
    assert_eq!(first.status, RunStatus::Completed);
    assert!(!model.cancelled.load(Ordering::Relaxed));
    assert!(observation_sources(&first.messages).is_empty());
    assert_eq!(
        runtime.inbox().pending_feedback_for(SESSION, AGENT).len(),
        1
    );
    let second = agent.run_with_deltas(None, &mut |_| Ok(()));
    assert_eq!(second.status, RunStatus::Completed);
    assert_eq!(observation_sources(&second.messages), ["queued"]);
    assert!(runtime
        .inbox()
        .pending_feedback_for(SESSION, AGENT)
        .is_empty());
}

#[test]
fn interruption_limit_keeps_the_feedback_and_reports_a_draft_marker() {
    let model = Arc::new(StreamingModel::default());
    let runtime = AgentRuntime::new(
        AgentConfig {
            max_feedback_interrupts: 0,
            ..config()
        },
        model,
        ToolRegistry::new(),
    );
    let mut agent = runtime.new_loop(SESSION, AGENT, 0, true);
    let mut text = String::new();
    let interrupted = agent.run_with_deltas(Some("request"), &mut |delta| {
        text.push_str(delta);
        if delta == "first answer" {
            runtime
                .feedback()
                .deliver(action("urgent", FeedbackDelivery::Interrupt))
                .unwrap();
        }
        Ok(())
    });
    assert_eq!(interrupted.status, RunStatus::MaxSteps);
    assert_eq!(interrupted.steps, 0);
    assert_eq!(text, "first answer\n[model draft interrupted]\n");
    assert!(interrupted.messages.is_empty());
    assert_eq!(
        runtime.inbox().pending_feedback_for(SESSION, AGENT).len(),
        1
    );
    let resumed = agent.run_with_deltas(None, &mut |_| Ok(()));
    assert_eq!(resumed.status, RunStatus::Completed);
    assert_eq!(resumed.messages[1].content.as_deref(), Some("request"));
    assert_eq!(observation_sources(&resumed.messages), ["urgent"]);
}

struct InterruptingTool;

impl Tool for InterruptingTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "signal".into(),
            description: "Deliver fixture feedback while a tool runs".into(),
            parameters: json!({"type": "object"}),
        }
    }

    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        context
            .runtime
            .feedback()
            .deliver(action("during tool", FeedbackDelivery::Interrupt))
            .unwrap();
        assert!(!context.cancellation.is_cancelled());
        Ok(ToolResult::ok(call, "finished"))
    }
}

struct ToolBatch(Mutex<Vec<Vec<Message>>>);

impl ModelClient for ToolBatch {
    fn complete(
        &self,
        messages: &[Message],
        _: &[Value],
        _: &AgentConfig,
    ) -> Result<Reply, ModelFailure> {
        let mut prompts = self.0.lock().unwrap();
        prompts.push(messages.to_vec());
        let message = if prompts.len() == 1 {
            Message::assistant_calls(
                None,
                vec![
                    call("signal", "signal"),
                    call("a", "count"),
                    call("b", "count"),
                ],
            )
        } else {
            Message::assistant("done")
        };
        Ok(Reply {
            message,
            usage: Default::default(),
        })
    }
}

#[test]
fn admitted_tool_finishes_and_skipped_calls_keep_their_result_ids() {
    let tools = ToolRegistry::new();
    let calls = Arc::new(AtomicUsize::new(0));
    tools.register(InterruptingTool);
    tools.register(CountCalls(calls.clone()));
    let model = Arc::new(ToolBatch(Mutex::default()));
    let runtime = AgentRuntime::new(config(), model.clone(), tools);
    let mut agent = runtime.new_loop(SESSION, AGENT, 0, true);
    let result = agent.run(Some("request"));
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.steps, 2);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let prompts = model.0.lock().unwrap();
    let prompt = &prompts[1];
    assert_eq!(prompt[1].tool_calls.len(), 3);
    for (message, (id, content)) in prompt[2..5].iter().zip([
        ("signal", "OK: finished"),
        (
            "a",
            "ERROR: tool call skipped before execution: feedback interrupt pending",
        ),
        (
            "b",
            "ERROR: tool call skipped before execution: feedback interrupt pending",
        ),
    ]) {
        assert_eq!(message.role, Role::Tool);
        assert_eq!(message.tool_call_id.as_deref(), Some(id));
        assert_eq!(message.content.as_deref(), Some(content));
    }
    assert_eq!(observation_sources(&prompt[5..]), ["during tool"]);
}

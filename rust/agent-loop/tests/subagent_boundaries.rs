//! Regression tests for continuation admission and the manager-to-feedback bridge.
use lll_agent_loop::model::FunctionCall;
use lll_agent_loop::subagent::{ControlAction, ControlRequest, DispatchRequest, SubAgentStatus};
use lll_agent_loop::tools::SubAgentTool;
use lll_agent_loop::{
    AgentConfig, AgentRuntime, Message, ModelClient, ModelCompletion, ModelContext, ModelFailure,
    Reply, Tool, ToolCall, ToolContext, ToolRegistry, ToolResult, ToolSchema,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

fn action(uid: &str, action: &str, extra: Value) -> ControlRequest {
    let mut value = extra;
    value["uid"] = json!(uid);
    value["action"] = json!(action);
    serde_json::from_value(value).unwrap()
}

fn dispatch(task: &str, background: bool) -> DispatchRequest {
    DispatchRequest {
        task: task.into(),
        background,
        ..DispatchRequest::default()
    }
}

fn bounded_wait(mut ready: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < until, "fixture deadline exceeded");
        std::thread::sleep(Duration::from_millis(2));
    }
}

struct BoundaryModel {
    entered: mpsc::Sender<()>,
    calls: AtomicUsize,
    prompts: Mutex<Vec<Vec<Message>>>,
    interruptible: bool,
}

impl ModelClient for BoundaryModel {
    fn complete(&self, _: &[Message], _: &[Value], _: &AgentConfig) -> Result<Reply, ModelFailure> {
        panic!("fixture requires cancellation context");
    }

    fn complete_with_context(
        &self,
        messages: &[Message],
        _: &[Value],
        _: &AgentConfig,
        context: &ModelContext<'_>,
    ) -> Result<ModelCompletion, ModelFailure> {
        self.prompts.lock().unwrap().push(messages.to_vec());
        let hold = messages.iter().any(|message| message.text() == "hold");
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let message = if hold || (self.interruptible && call == 0) {
            let _ = self.entered.send(());
            bounded_wait(|| context.cancellation.is_cancelled());
            // Successful stale replies must be rejected at commit, not executed.
            Message::assistant_calls(
                None,
                vec![ToolCall {
                    id: "stale".into(),
                    kind: "function".into(),
                    function: FunctionCall {
                        name: "effect".into(),
                        arguments: "{}".into(),
                    },
                }],
            )
        } else {
            Message::assistant("fresh answer")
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

struct Effect(Arc<AtomicUsize>);
impl Tool for Effect {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "effect".into(),
            description: "count a committed side effect".into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn execute(&self, _: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(ToolResult::ok(call, "counted"))
    }
}

fn fixture(
    interruptible: bool,
    slots: usize,
) -> (
    AgentRuntime,
    Arc<BoundaryModel>,
    mpsc::Receiver<()>,
    Arc<AtomicUsize>,
) {
    let (entered, ready) = mpsc::channel();
    let model = Arc::new(BoundaryModel {
        entered,
        calls: AtomicUsize::new(0),
        prompts: Mutex::default(),
        interruptible,
    });
    let effects = Arc::new(AtomicUsize::new(0));
    let tools = ToolRegistry::new();
    tools.register(SubAgentTool);
    tools.register(Effect(effects.clone()));
    let runtime = AgentRuntime::new(
        AgentConfig {
            max_subagent_parallelism: slots,
            max_retries: 0,
            tool_timeout_millis: 0,
            subagent_timeout_millis: 10_000,
            ..AgentConfig::default()
        },
        model.clone(),
        tools,
    );
    (runtime, model, ready, effects)
}

#[test]
fn replacing_a_root_does_not_reuse_its_aborted_lifetime_token() {
    let (runtime, _, _, _) = fixture(false, 1);
    let first = runtime.new_loop("s", "main", 0, true);
    first.abort();
    let _second = runtime.new_loop("s", "main", 0, true);
    let context = runtime.subagent_context("s", "main").unwrap();
    let result = runtime
        .dispatch_subagent(&context, dispatch("done", false))
        .unwrap();
    assert_eq!(result.status, SubAgentStatus::Completed);
    assert!(
        runtime.inbox().pending_messages_for("s", "main").is_empty(),
        "foreground must not duplicate its inline result"
    );
}

#[test]
fn a_rejected_continuation_does_not_leave_duplicate_feedback_or_destroy_the_result() {
    let (runtime, _, entered, _) = fixture(false, 1);
    let _parent = runtime.new_loop("s", "main", 0, true);
    let context = runtime.subagent_context("s", "main").unwrap();
    let done = runtime
        .dispatch_subagent(&context, dispatch("done", false))
        .unwrap();
    let held = runtime
        .dispatch_subagent(&context, dispatch("hold", true))
        .unwrap();
    entered.recv_timeout(Duration::from_secs(3)).unwrap();
    let result = runtime
        .control_subagents(
            "s",
            "main",
            action(&done.uid, "send_message", json!({"message":"retry me"})),
        )
        .unwrap();
    assert!(result[0]
        .error
        .as_deref()
        .is_some_and(|error| error.contains("limit")));
    let unchanged = runtime
        .query_subagents("s", "main", Some(&done.uid))
        .unwrap()
        .remove(0);
    assert_eq!(unchanged.status, SubAgentStatus::Completed);
    assert_eq!(unchanged.output, done.output);
    assert_eq!(unchanged.task_uid, done.task_uid);
    assert!(runtime
        .inbox()
        .pending_feedback_for("s", &done.uid)
        .is_empty());
    runtime
        .control_subagents("s", "main", action(&held.uid, "cancel", json!({})))
        .unwrap();
    bounded_wait(|| runtime.active_subagent_count() == 0);
    let canceled = runtime
        .control_subagents("s", "main", action(&done.uid, "cancel", json!({})))
        .unwrap();
    assert!(canceled[0].skipped);
    assert_eq!(canceled[0].status, SubAgentStatus::Completed);
}

#[test]
fn send_message_interrupt_withdraws_the_stale_model_attempt_and_its_tools() {
    let (runtime, model, entered, effects) = fixture(true, 1);
    let _parent = runtime.new_loop("s", "main", 0, true);
    let context = runtime.subagent_context("s", "main").unwrap();
    let child = runtime
        .dispatch_subagent(&context, dispatch("initial", true))
        .unwrap();
    entered.recv_timeout(Duration::from_secs(3)).unwrap();
    let result = runtime
        .control_subagents(
            "s",
            "main",
            action(
                &child.uid,
                "send_message",
                json!({"message":"new target", "delivery":"interrupt"}),
            ),
        )
        .unwrap();
    assert!(result[0].error.is_none());
    bounded_wait(|| runtime.active_subagent_count() == 0);
    let child = runtime
        .query_subagents("s", "main", Some(&child.uid))
        .unwrap()
        .remove(0);
    assert_eq!(child.status, SubAgentStatus::Completed);
    assert_eq!(child.output, "fresh answer");
    assert_eq!(
        effects.load(Ordering::SeqCst),
        0,
        "tools from the rejected draft must never execute"
    );
    let prompts = model.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1]
        .iter()
        .any(|message| message.text().contains("new target")));
    assert!(prompts[1]
        .iter()
        .all(|message| message.tool_calls.iter().all(|call| call.id != "stale")));
    assert_eq!(runtime.inbox().pending_messages_for("s", "main").len(), 1);
}

#[test]
fn raw_request_protocol_never_grants_the_user_actor_to_a_model() {
    let request = serde_json::from_value::<ControlRequest>(json!({
        "action":"approval", "decision":"approve", "as_user":true
    }));
    assert!(request.is_err());
    assert_eq!(
        action("a", "cancel", json!({})).action,
        ControlAction::Cancel
    );
}

#[test]
fn host_registration_after_root_creation_only_reaches_new_delegations() {
    let (entered, _ready) = mpsc::channel();
    let model = Arc::new(BoundaryModel {
        entered,
        calls: AtomicUsize::new(0),
        prompts: Mutex::default(),
        interruptible: false,
    });
    let tools = ToolRegistry::new();
    tools.register(SubAgentTool);
    let runtime = AgentRuntime::new(AgentConfig::default(), model, tools);
    let _parent = runtime.new_loop("s", "main", 0, true);
    let context = runtime.subagent_context("s", "main").unwrap();
    let old_child = runtime
        .dispatch_subagent(&context, dispatch("before registration", false))
        .unwrap();
    assert!(!old_child.allowed_tools.iter().any(|name| name == "effect"));

    let effects = Arc::new(AtomicUsize::new(0));
    runtime.tools().register(Effect(effects.clone()));
    let call = ToolCall {
        id: "effect-1".into(),
        kind: "function".into(),
        function: FunctionCall {
            name: "effect".into(),
            arguments: "{}".into(),
        },
    };
    let root_result = lll_agent_loop::tool_loop::ToolLoop::execute_one(&context, &call);
    assert!(
        !root_result.error,
        "root must retain the live host registry"
    );
    assert_eq!(effects.load(Ordering::SeqCst), 1);

    let old_context = runtime.subagent_context("s", &old_child.uid).unwrap();
    let old_result = lll_agent_loop::tool_loop::ToolLoop::execute_one(&old_context, &call);
    assert!(
        old_result.error,
        "existing child permissions must not widen"
    );
    assert_eq!(effects.load(Ordering::SeqCst), 1);

    let new_child = runtime
        .dispatch_subagent(&context, dispatch("after registration", false))
        .unwrap();
    assert!(new_child.allowed_tools.iter().any(|name| name == "effect"));
    let new_context = runtime.subagent_context("s", &new_child.uid).unwrap();
    let new_result = lll_agent_loop::tool_loop::ToolLoop::execute_one(&new_context, &call);
    assert!(!new_result.error);
    assert_eq!(effects.load(Ordering::SeqCst), 2);
}

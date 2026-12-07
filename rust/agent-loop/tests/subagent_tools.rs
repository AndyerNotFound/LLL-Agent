//! Integration coverage for the model-facing sub-agent tools.
//!
//! Every assertion here sits on the *tool boundary*: how strictly arguments are read, what
//! JSON the model gets back, and how the stable agent uid is kept apart from the internal
//! `task_uid` of one round. Execution semantics stay with the supervisor and are asserted
//! only where the contract pins them: one poll task per round, a follow-up resuming the
//! same uid, and a reroll allocating a new one.
//!
//! Child turns are answered by a rule, never by a positional script: a sub-agent runs on
//! its own thread, so a shared queue would race with the parent.

use lll_agent_loop::model::{
    FunctionCall, Message, ModelClient, ModelFailure, ModelFailureKind, Reply, ToolCall, Usage,
};
use lll_agent_loop::task::{TaskKind, TaskMode};
use lll_agent_loop::tool_loop::ToolLoop;
use lll_agent_loop::tools::{ControlSubAgentTool, DispatchSubAgentTool, InspectTool};
use lll_agent_loop::{
    AgentConfig, AgentLoop, AgentRuntime, Tool, ToolContext, ToolExecutionMode, ToolRegistry,
    ToolResult,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Answers delegated turns from a rule and everything else from a fixed line.
///
/// The supervisor keeps the "delegated sub-agent" marker in every child system prompt, so
/// this branch is deterministic even when several children run at once.
struct TestModel {
    gate: Option<Arc<Gate>>,
    fail_first_child: bool,
    child_calls: AtomicUsize,
}

impl TestModel {
    fn answering() -> Self {
        Self {
            gate: None,
            fail_first_child: false,
            child_calls: AtomicUsize::new(0),
        }
    }

    fn gated(gate: Arc<Gate>) -> Self {
        Self {
            gate: Some(gate),
            ..Self::answering()
        }
    }

    /// Fails the first delegated turn and answers every later one.
    fn failing_once() -> Self {
        Self {
            fail_first_child: true,
            ..Self::answering()
        }
    }
}

impl ModelClient for TestModel {
    fn complete(
        &self,
        messages: &[Message],
        _tools: &[Value],
        _config: &AgentConfig,
    ) -> Result<Reply, ModelFailure> {
        let delegated = messages
            .iter()
            .any(|message| message.text().contains("delegated sub-agent"));
        if !delegated {
            return Ok(Reply {
                message: Message::assistant("parent answer"),
                usage: Usage::default(),
            });
        }
        let call = self.child_calls.fetch_add(1, Ordering::AcqRel);
        if self.fail_first_child && call == 0 {
            return Err(ModelFailure::new(
                ModelFailureKind::Fatal,
                "scripted child failure",
            ));
        }
        if let Some(gate) = &self.gate {
            gate.wait();
        }
        let turn = call + 1;
        Ok(Reply {
            message: Message::assistant(format!("child answer {turn}")),
            usage: Usage::default(),
        })
    }
}

/// One-shot release flag for blocked child turns.
///
/// The wait is bounded so a failing assertion can never wedge the suite: the blocked
/// attempt gives up on its own instead of waiting for a test that will never release it.
struct Gate {
    open: Mutex<bool>,
    signal: Condvar,
}

impl Gate {
    fn shared() -> Arc<Self> {
        Arc::new(Self {
            open: Mutex::new(false),
            signal: Condvar::new(),
        })
    }

    fn wait(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut open = self.open.lock().expect("gate poisoned");
        while !*open {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return;
            }
            let (next, _) = self
                .signal
                .wait_timeout(open, remaining)
                .expect("gate poisoned");
            open = next;
        }
    }

    fn release(&self) {
        *self.open.lock().expect("gate poisoned") = true;
        self.signal.notify_all();
    }
}

fn runtime(model: TestModel) -> AgentRuntime {
    let tools = ToolRegistry::new();
    tools.register(DispatchSubAgentTool);
    tools.register(InspectTool);
    tools.register(ControlSubAgentTool);
    AgentRuntime::new(AgentConfig::default(), Arc::new(model), tools)
}

/// Register `agent` as a root of the shared session and return a tool context for it.
///
/// The loop handle is handed back on purpose: the caller keeps it alive for the whole
/// test, because binding it to `_` would drop the registration immediately.
fn root(runtime: &AgentRuntime, agent: &str) -> (AgentLoop, ToolContext) {
    let handle = runtime.new_loop("session", agent, 0, true);
    let context = runtime
        .subagent_context("session", agent)
        .expect("constructing the loop registers the root");
    (handle, context)
}

fn call(id: &str, name: &str, args: Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        kind: "function".into(),
        function: FunctionCall {
            name: name.into(),
            arguments: args.to_string(),
        },
    }
}

fn invoke(context: &ToolContext, name: &str, args: Value) -> ToolResult {
    ToolLoop::execute_one(context, &call("call-1", name, args))
}

fn dispatch(context: &ToolContext, args: Value) -> ToolResult {
    invoke(context, "dispatch_sub_agent", args)
}

fn query(context: &ToolContext, args: Value) -> ToolResult {
    invoke(context, "inspect", args)
}

fn control(context: &ToolContext, args: Value) -> ToolResult {
    invoke(context, "control_sub_agent", args)
}

/// Parse a successful tool result; a failed call is a test failure, not a payload.
fn payload(result: &ToolResult) -> Value {
    assert!(!result.error, "tool call failed: {}", result.content);
    serde_json::from_str(&result.content)
        .unwrap_or_else(|error| panic!("tool content is not JSON ({error}): {}", result.content))
}

/// The agent snapshot inside an `inspect` answer.
fn inspected(result: &ToolResult) -> Value {
    payload(result)["agent"].clone()
}

/// The direct children inside an `inspect` answer; absent means none.
fn listed(result: &ToolResult) -> Vec<Value> {
    payload(result)["sub_agents"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// Non-panicking variant for use inside `wait_until` predicates.
fn payload_ok(result: &ToolResult) -> Option<Value> {
    if result.error {
        return None;
    }
    serde_json::from_str(&result.content).ok()
}

fn wait_until(mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn dispatch_schema_pins_task_and_optional_controls() {
    let schema = DispatchSubAgentTool.schema();
    assert_eq!(schema.name, "dispatch_sub_agent");
    let parameters = &schema.parameters;
    assert_eq!(parameters["type"], json!("object"));
    assert_eq!(parameters["required"], json!(["task"]));
    assert_eq!(parameters["additionalProperties"], json!(false));
    assert_eq!(parameters["properties"]["task"]["type"], json!("string"));
    assert_eq!(
        parameters["properties"]["background"]["type"],
        json!("boolean")
    );
    assert_eq!(
        parameters["properties"]["background"]["default"],
        json!(true),
        "the schema documents that dispatch defaults to background"
    );

    // Optional knobs the supervisor may prune per host configuration are part of the
    // schema by definition; nothing but `task` is ever required.
    for optional in ["name", "model", "approver"] {
        assert_eq!(
            parameters["properties"][optional]["type"],
            json!("string"),
            "{optional} must stay an optional string"
        );
    }
    assert_eq!(
        parameters["properties"]["allowed_tools"]["type"],
        json!("array")
    );
    assert_eq!(
        parameters["properties"]["allowed_tools"]["items"]["type"],
        json!("string")
    );

    let inline = call("c1", "dispatch_sub_agent", json!({"task": "x"}));
    assert_eq!(
        DispatchSubAgentTool
            .execution_mode(&inline)
            .expect("no argument may change the routing shape"),
        ToolExecutionMode::Foreground,
        "the supervisor owns admission and the wait, so the tool stays inline"
    );
    assert_eq!(DispatchSubAgentTool.task_kind(), TaskKind::SubAgent);
}

#[test]
fn query_and_control_schemas_pin_their_request_shapes() {
    let query_schema = InspectTool.schema();
    assert_eq!(query_schema.name, "inspect");
    assert_eq!(query_schema.parameters["required"], json!([]));
    assert_eq!(
        query_schema.parameters["additionalProperties"],
        json!(false)
    );
    assert_eq!(
        query_schema.parameters["properties"]["uid"]["type"],
        json!("string")
    );
    assert_eq!(
        query_schema.parameters["properties"]["uid"]["minLength"],
        json!(1)
    );

    let control_schema = ControlSubAgentTool.schema();
    assert_eq!(control_schema.name, "control_sub_agent");
    let parameters = &control_schema.parameters;
    assert_eq!(parameters["required"], json!(["action"]));
    assert_eq!(parameters["additionalProperties"], json!(false));
    assert_eq!(
        parameters["properties"]["action"]["enum"],
        json!(["cancel", "send_message", "approval", "reroll"])
    );
    assert_eq!(
        parameters["properties"]["delivery"]["enum"],
        json!(["inbox", "interrupt"])
    );
    assert_eq!(
        parameters["properties"]["delivery"]["default"],
        json!("inbox"),
        "an omitted delivery must read as inbox"
    );
    assert_eq!(
        parameters["properties"]["decision"]["enum"],
        json!(["approve", "deny"])
    );
    for optional in ["uid", "message", "approval_id", "reason"] {
        assert_eq!(
            parameters["properties"][optional]["type"],
            json!("string"),
            "{optional} must be an optional string"
        );
    }
}

#[test]
fn old_prompt_and_foreground_arguments_are_rejected() {
    let runtime = runtime(TestModel::answering());
    let (_parent, context) = root(&runtime, "parent");

    // One old name at a time, so the message can only name the field that was sent.
    let old_prompt = dispatch(&context, json!({"prompt": "say something"}));
    assert!(
        old_prompt.error,
        "the old interface is gone: {}",
        old_prompt.content
    );
    assert!(
        old_prompt.content.contains("unknown field `prompt`"),
        "{}",
        old_prompt.content
    );
    assert!(
        !old_prompt.content.contains("say something"),
        "a rejected argument must not be echoed back: {}",
        old_prompt.content
    );

    let old_foreground = dispatch(
        &context,
        json!({"task": "say something", "foreground": false}),
    );
    assert!(old_foreground.error);
    assert!(
        old_foreground
            .content
            .contains("unknown field `foreground`"),
        "{}",
        old_foreground.content
    );
    assert!(
        runtime.tasks().is_empty(),
        "a rejected call must never reach the supervisor"
    );
    assert!(listed(&query(&context, json!({}))).is_empty());
}

#[test]
fn malformed_dispatch_fields_are_rejected_without_echoing_values() {
    let runtime = runtime(TestModel::answering());
    let (_parent, context) = root(&runtime, "parent");

    let cases = [
        (json!({"task": 5}), "field `task` must be a string"),
        (
            json!({"task": "x", "background": "yes"}),
            "field `background` must be a boolean",
        ),
        (
            json!({"task": "x", "allowed_tools": [1, 2]}),
            "field `allowed_tools` must be an array of strings",
        ),
        (
            json!({"task": "x", "approver": ["user"]}),
            "field `approver` must be a string",
        ),
        (json!({"task": "   "}), "field `task` must not be empty"),
        (json!({"background": true}), "missing required field `task`"),
        (json!({"task": null}), "field `task` must not be null"),
    ];
    for (args, expected) in cases {
        let result = dispatch(&context, args.clone());
        assert!(result.error, "{args} must be rejected");
        assert!(
            result.content.contains(expected),
            "{args} => {}",
            result.content
        );
    }

    let secret = dispatch(&context, json!({"task": "x", "name": ["hunter2"]}));
    assert!(secret.error);
    assert!(
        !secret.content.contains("hunter2"),
        "schema errors must stay redacted: {}",
        secret.content
    );
    assert!(runtime.tasks().is_empty(), "nothing may start on bad input");
}

#[test]
fn background_dispatch_answers_with_the_stable_uid_and_one_queryable_agent() {
    let runtime = runtime(TestModel::answering());
    let (_parent, context) = root(&runtime, "parent");

    let outcome = dispatch(&context, json!({"task": "say something", "name": "helper"}));
    assert!(!outcome.error, "dispatch failed: {}", outcome.content);
    let uid = outcome
        .task_uid
        .clone()
        .expect("a background dispatch reports the uid it is addressed by");
    let snapshot = payload(&outcome);
    assert_eq!(
        snapshot["uid"],
        json!(uid),
        "the tool handle is the stable agent uid"
    );
    assert_eq!(snapshot["name"], json!("helper"));
    assert_ne!(snapshot["status"], json!("Failure"));
    assert!(
        snapshot["task_uid"].is_string(),
        "the snapshot exposes the internal execution handle next to the stable uid"
    );

    assert!(
        wait_until(|| {
            let result = query(&context, json!({"uid": uid}));
            payload_ok(&result).is_some_and(|value| value["agent"]["status"] == json!("Completed"))
        }),
        "the sub-agent must reach Completed without the model polling it"
    );

    let single = query(&context, json!({"uid": uid}));
    let snapshot = inspected(&single);
    assert!(
        snapshot.is_object(),
        "a uid answers with exactly one object: {}",
        single.content
    );
    assert_eq!(snapshot["uid"], json!(uid));
    assert_eq!(snapshot["status"], json!("Completed"));
    assert!(snapshot["output"]
        .as_str()
        .unwrap_or_default()
        .contains("child answer"));

    let items = listed(&query(&context, json!({})));
    assert_eq!(items.len(), 1, "one dispatch, one direct child");
    assert_eq!(items[0]["uid"], json!(uid));
}

#[test]
fn foreground_dispatch_returns_the_finished_snapshot_inline() {
    let runtime = runtime(TestModel::answering());
    let (_parent, context) = root(&runtime, "parent");

    let outcome = dispatch(
        &context,
        json!({"task": "say something", "background": false}),
    );
    assert!(!outcome.error, "dispatch failed: {}", outcome.content);
    assert!(
        outcome.task_uid.is_none(),
        "a foreground dispatch is not a background handle"
    );
    let snapshot = payload(&outcome);
    assert_eq!(snapshot["status"], json!("Completed"));
    assert!(snapshot["output"]
        .as_str()
        .unwrap_or_default()
        .contains("child answer"));

    let tasks = runtime.tasks().of_session("session");
    assert_eq!(tasks.len(), 1, "one round, one execution record");
    assert_eq!(tasks[0].kind, TaskKind::SubAgent);
    assert_eq!(
        tasks[0].mode,
        TaskMode::Poll,
        "sub-agent execution stays a poll task even when the caller waits inline"
    );
    // The supervisor settles the conversation before it closes the execution record,
    // so the record may still read running at the instant the snapshot is returned.
    assert!(
        wait_until(|| runtime
            .tasks()
            .of_session("session")
            .first()
            .is_some_and(|task| task.is_done())),
        "the foreground wait must end with a finished execution record"
    );
}

#[test]
fn a_completed_agent_resumes_under_the_same_uid_after_a_follow_up() {
    let runtime = runtime(TestModel::answering());
    let (_parent, context) = root(&runtime, "parent");

    let started = payload(&dispatch(
        &context,
        json!({"task": "first round", "background": false}),
    ));
    let uid = started["uid"]
        .as_str()
        .expect("the snapshot carries the stable uid")
        .to_string();
    let first_task_uid = started["task_uid"].clone();

    let outcome = control(
        &context,
        json!({"uid": uid, "action": "send_message", "message": "check once more"}),
    );
    assert!(!outcome.error, "control failed: {}", outcome.content);
    let results = payload(&outcome);
    let results = results
        .as_array()
        .expect("control answers with one result per target");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["uid"], json!(uid), "the stable uid survives");
    assert!(results[0]["error"].is_null(), "{}", outcome.content);
    assert!(
        results[0]["new_uid"].is_null(),
        "a follow-up is not a reroll"
    );

    assert!(
        wait_until(|| {
            let listing = payload_ok(&query(&context, json!({})));
            listing
                .as_ref()
                .and_then(|value| value["sub_agents"].as_array())
                .is_some_and(|items| {
                    items.len() == 1
                        && items[0]["uid"] == json!(uid)
                        && items[0]["status"] == json!("Completed")
                })
        }),
        "the resumed agent must settle back to Completed"
    );

    let resumed = inspected(&query(&context, json!({"uid": uid})));
    assert_eq!(resumed["uid"], json!(uid));
    assert!(
        resumed["output"]
            .as_str()
            .unwrap_or_default()
            .contains("child answer"),
        "the follow-up produced a fresh answer: {}",
        resumed["output"]
    );
    assert!(
        resumed["task_uid"].is_string(),
        "the resumed round has its own execution handle"
    );
    assert_ne!(
        resumed["task_uid"], first_task_uid,
        "resuming keeps the agent uid but allocates a new internal task"
    );

    // Continuing is the only way forward for a finished conversation: reroll refuses it
    // and must not allocate a replacement record.
    let rejected = control(&context, json!({"uid": uid, "action": "reroll"}));
    let refused = if rejected.error {
        true
    } else {
        payload(&rejected)
            .as_array()
            .is_some_and(|results| results.iter().any(|result| !result["error"].is_null()))
    };
    assert!(
        refused,
        "a completed agent cannot be rerolled: {}",
        rejected.content
    );
    assert_eq!(
        listed(&query(&context, json!({}))).len(),
        1,
        "a refused reroll must not create a record"
    );
}

#[test]
fn query_and_control_are_scoped_to_direct_children() {
    let runtime = runtime(TestModel::answering());
    let (_parent, parent_context) = root(&runtime, "parent");
    let (_sibling, sibling_context) = root(&runtime, "sibling");

    let started = payload(&dispatch(&parent_context, json!({"task": "say something"})));
    let uid = started["uid"].as_str().expect("stable uid").to_string();

    let peek = query(&sibling_context, json!({"uid": uid}));
    assert!(
        peek.error,
        "a different agent must not read this child: {}",
        peek.content
    );
    assert!(
        listed(&query(&sibling_context, json!({}))).is_empty(),
        "scope is direct children only, so a sibling session member sees none"
    );
    assert!(
        !query(&parent_context, json!({"uid": uid})).error,
        "the dispatching agent keeps access to its own child"
    );

    let foreign_control = control(
        &sibling_context,
        json!({"uid": uid, "action": "cancel", "reason": "not mine"}),
    );
    assert!(
        foreign_control.error,
        "control is scoped like query: {}",
        foreign_control.content
    );
}

#[test]
fn query_rejects_a_blank_uid() {
    let runtime = runtime(TestModel::answering());
    let (_parent, context) = root(&runtime, "parent");

    let blank = query(&context, json!({"uid": "   "}));
    assert!(blank.error);
    assert!(
        blank.content.contains("field `uid` must not be empty"),
        "{}",
        blank.content
    );

    let unknown = query(&context, json!({"uid": "nope", "extra": 1}));
    assert!(unknown.error);
    assert!(
        unknown.content.contains("unknown field `extra`"),
        "{}",
        unknown.content
    );
}

#[test]
fn control_rejects_malformed_requests() {
    let runtime = runtime(TestModel::answering());
    let (_parent, context) = root(&runtime, "parent");

    let cases = [
        (json!({}), "missing required field `action`"),
        (
            json!({"action": "explode"}),
            "field `action` must be one of: cancel, send_message, approval, reroll",
        ),
        (
            json!({"action": "cancel", "bogus": 1}),
            "unknown field `bogus`",
        ),
        (
            json!({"action": "cancel", "approval_id": 5}),
            "field `approval_id` must be a string",
        ),
        (
            json!({"action": "cancel", "delivery": "now"}),
            "field `delivery` must be one of: inbox, interrupt",
        ),
        (
            json!({"action": "cancel", "decision": "maybe"}),
            "field `decision` must be one of: approve, deny",
        ),
        (
            json!({"action": "cancel", "uid": "  "}),
            "field `uid` must not be empty",
        ),
        (
            json!({"action": "reroll"}),
            "action `reroll` requires a `uid`",
        ),
    ];
    for (args, expected) in cases {
        let result = control(&context, args.clone());
        assert!(result.error, "{args} must be rejected");
        assert!(
            result.content.contains(expected),
            "{args} => {}",
            result.content
        );
    }
    assert!(runtime.tasks().is_empty(), "nothing may start on bad input");
}

#[test]
fn control_reports_an_unknown_target() {
    let runtime = runtime(TestModel::answering());
    let (_parent, context) = root(&runtime, "parent");

    let result = control(
        &context,
        json!({"uid": "sub-does-not-exist", "action": "cancel"}),
    );
    assert!(result.error, "an unknown uid cannot be controlled");
    assert!(!result.content.is_empty());
    assert!(listed(&query(&context, json!({}))).is_empty());
}

#[test]
fn a_running_child_reports_the_exact_pending_status_word() {
    let gate = Gate::shared();
    let runtime = runtime(TestModel::gated(gate.clone()));
    let (_parent, context) = root(&runtime, "parent");

    let started = payload(&dispatch(&context, json!({"task": "hold on"})));
    let uid = started["uid"].as_str().expect("stable uid").to_string();
    assert_eq!(
        started["status"],
        json!("In pending"),
        "the status word is part of the wire protocol"
    );
    assert_eq!(
        inspected(&query(&context, json!({"uid": uid})))["status"],
        json!("In pending"),
        "query reads the same word while the attempt is uncommitted"
    );

    gate.release();
}

#[test]
fn reroll_allocates_a_new_uid_and_keeps_the_source_record() {
    let runtime = runtime(TestModel::failing_once());
    let (_parent, context) = root(&runtime, "parent");

    let started = payload(&dispatch(&context, json!({"task": "doomed run"})));
    let uid = started["uid"].as_str().expect("stable uid").to_string();
    assert!(
        wait_until(|| {
            payload_ok(&query(&context, json!({"uid": uid})))
                .is_some_and(|value| value["agent"]["status"] == json!("Failure"))
        }),
        "the scripted child must fail"
    );
    let failed = inspected(&query(&context, json!({"uid": uid})));
    assert!(failed["error"].is_string(), "a failure carries its reason");

    let outcome = control(
        &context,
        json!({"uid": uid, "action": "reroll", "reason": "retry the failed round"}),
    );
    assert!(!outcome.error, "reroll failed: {}", outcome.content);
    let results = payload(&outcome);
    let results = results.as_array().expect("control answers with results");
    assert_eq!(results.len(), 1);
    assert_eq!(
        results[0]["uid"],
        json!(uid),
        "the result names the source the request was addressed to"
    );
    let new_uid = results[0]["new_uid"]
        .as_str()
        .expect("reroll reports the new stable uid")
        .to_string();
    assert_ne!(new_uid, uid, "reroll is a new agent, not a reuse");
    assert!(results[0]["error"].is_null(), "{}", outcome.content);

    let listing = payload(&query(&context, json!({})));
    let items = listing["sub_agents"]
        .as_array()
        .expect("listing is an array");
    assert_eq!(items.len(), 2, "source and reroll stay visible: {listing}");
    let find = |wanted: &str| {
        items
            .iter()
            .find(|item| item.get("uid").and_then(Value::as_str) == Some(wanted))
    };
    let source = find(&uid).expect("the source record is retained");
    assert_eq!(
        source["status"],
        json!("Failure"),
        "the source keeps its history"
    );
    let fresh = find(&new_uid).expect("the rerolled agent is listed");
    assert_eq!(
        fresh["reroll_of"],
        json!(uid),
        "the new agent records its lineage"
    );
    assert_ne!(fresh["status"], json!("Failure"));
    assert!(
        wait_until(|| {
            payload_ok(&query(&context, json!({"uid": new_uid})))
                .is_some_and(|value| value["agent"]["status"] == json!("Completed"))
        }),
        "the rerolled agent runs to completion"
    );
}

#[test]
fn duplicate_request_fields_are_rejected_before_any_work_is_admitted() {
    let runtime = runtime(TestModel::answering());
    let (_parent, context) = root(&runtime, "parent");
    for (name, raw) in [
        (
            "dispatch_sub_agent",
            r#"{"task":"first-value","task":"second-value"}"#,
        ),
        (
            "inspect",
            r#"{"uid":"first-value","uid":"second-value"}"#,
        ),
        (
            "control_sub_agent",
            r#"{"action":"cancel","action":"cancel"}"#,
        ),
    ] {
        let mut request = call("duplicate", name, json!({}));
        request.function.arguments = raw.into();
        let result = ToolLoop::execute_one(&context, &request);
        assert!(result.error, "duplicate fields must be rejected for {name}");
        assert!(result
            .content
            .contains("arguments do not match the tool schema"));
        assert!(!result.content.contains("first-value"));
        assert!(!result.content.contains("second-value"));
    }
    assert!(runtime.tasks().is_empty());
    let mut request = call("empty", "inspect", json!({}));
    request.function.arguments = "   ".into();
    assert_eq!(
        payload(&ToolLoop::execute_one(&context, &request))["kind"],
        json!("list")
    );
}

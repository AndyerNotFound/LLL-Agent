//! Runtime-policy coverage for the sub-agent supervisor.
//!
//! Everything here drives the [`AgentRuntime`] seam — `dispatch_subagent`,
//! `query_subagents`, `control_subagents`, the trusted user lane, and the inherited
//! context a root hands to the supervisor. The model-facing tool envelope (argument
//! parsing, error wording, schema shape) is covered by `tests/subagent_tools.rs`; this
//! file is about the policies themselves: inheritance and narrowing, route selection,
//! the three approval actors, continuation identity, step/timeout failures, reroll, and
//! cancellation scoping.
//!
//! Concurrency discipline: a child runs on its own thread, so nothing here sleeps its
//! way to a conclusion. A test either takes a foreground dispatch (which returns exactly
//! at completion or at an approval boundary), or waits on a channel the test itself
//! owns, or polls the documented read API against a hard deadline. Every wait is
//! bounded, so a wedged child fails an assertion instead of hanging the suite.
//!
//! Models are deterministic in-memory rules. The delegation marker the supervisor
//! appends to a child's system prompt is how a reply rule tells a root's turn, a child's
//! turn, and a grandchild's turn apart: the marker is nestable, so counting occurrences
//! gives the delegation depth. The second plan argument is the number of assistant
//! messages already committed in that conversation, which restarts at zero for every new
//! conversation instead of drifting between siblings.

use lll_agent_loop::model::{
    FunctionCall, Message, ModelClient, ModelFailure, Reply, Role, ToolCall, Usage,
};
use lll_agent_loop::subagent::{
    ApprovalDecision, ApprovalRequest, ApprovalStatus, Approver, ControlAction, ControlRequest,
    ControlResult, DispatchRequest, MessageDelivery, SubAgentSnapshot, SubAgentStatus,
};
use lll_agent_loop::tool_loop::ToolLoop;
use lll_agent_loop::{
    AgentConfig, AgentLoop, AgentRuntime, TaskKind, TaskMode, TaskState, Tool, ToolContext,
    ToolRegistry, ToolResult, ToolSchema,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The marker the supervisor prepends to every delegated prompt.
const DELEGATION_MARKER: &str = "delegated sub-agent";

/// How long a single expectation may wait before the test calls it broken.
const WAIT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Deterministic models
// ---------------------------------------------------------------------------

/// `(delegation depth, committed assistant turns) -> reply`.
type Plan = dyn Fn(usize, usize) -> Reply + Send + Sync;

/// One recorded model call, with the prompt it answered.
#[derive(Clone, Debug)]
struct Prompt {
    depth: usize,
    assistant_turns: usize,
    messages: Vec<Message>,
}

impl Prompt {
    /// All system text the model saw, joined in transcript order.
    fn system(&self) -> String {
        self.messages
            .iter()
            .filter(|message| message.role == Role::System)
            .map(|message| message.text())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The whole prompt as one searchable string.
    fn all_text(&self) -> String {
        self.messages
            .iter()
            .map(|message| message.text())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// One model call, announced as it happens so a test can order itself against the
/// child thread instead of sleeping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Turn {
    depth: usize,
    assistant_turns: usize,
}

struct TestModel {
    routes: Vec<String>,
    plan: Arc<Plan>,
    calls: Mutex<HashMap<usize, usize>>,
    prompts: Mutex<Vec<Prompt>>,
    notify: Mutex<Option<mpsc::Sender<Turn>>>,
}

impl TestModel {
    fn new(plan: impl Fn(usize, usize) -> Reply + Send + Sync + 'static) -> Self {
        Self {
            routes: Vec::new(),
            plan: Arc::new(plan),
            calls: Mutex::new(HashMap::new()),
            prompts: Mutex::new(Vec::new()),
            notify: Mutex::new(None),
        }
    }

    /// A model that registers the named routes for optional child selection.
    fn with_routes(
        routes: &[&str],
        plan: impl Fn(usize, usize) -> Reply + Send + Sync + 'static,
    ) -> Self {
        Self {
            routes: routes.iter().map(|route| (*route).to_string()).collect(),
            ..Self::new(plan)
        }
    }

    /// Announce every model call on `notify`.
    fn notified(
        plan: impl Fn(usize, usize) -> Reply + Send + Sync + 'static,
        notify: mpsc::Sender<Turn>,
    ) -> Self {
        Self {
            notify: Mutex::new(Some(notify)),
            ..Self::new(plan)
        }
    }

    /// Model calls made by conversations at this delegation depth.
    fn calls_at(&self, depth: usize) -> usize {
        self.calls
            .lock()
            .expect("call log poisoned")
            .get(&depth)
            .copied()
            .unwrap_or(0)
    }

    /// The most recent prompt recorded for one conversation shape.
    fn prompt(&self, depth: usize, assistant_turns: usize) -> Prompt {
        self.prompts
            .lock()
            .expect("prompt log poisoned")
            .iter()
            .rfind(|prompt| prompt.depth == depth && prompt.assistant_turns == assistant_turns)
            .cloned()
            .unwrap_or_else(|| {
                panic!("no model call recorded at depth {depth} with {assistant_turns} committed turns")
            })
    }
}

impl ModelClient for TestModel {
    fn available_routes(&self) -> Vec<String> {
        self.routes.clone()
    }

    fn complete(
        &self,
        messages: &[Message],
        _tools: &[Value],
        _config: &AgentConfig,
    ) -> Result<Reply, ModelFailure> {
        let depth = delegation_depth(messages);
        let assistant_turns = messages
            .iter()
            .filter(|message| message.role == Role::Assistant)
            .count();
        *self
            .calls
            .lock()
            .expect("call log poisoned")
            .entry(depth)
            .or_insert(0) += 1;
        self.prompts
            .lock()
            .expect("prompt log poisoned")
            .push(Prompt {
                depth,
                assistant_turns,
                messages: messages.to_vec(),
            });
        if let Some(notify) = self
            .notify
            .lock()
            .expect("notify channel poisoned")
            .as_ref()
        {
            let _ = notify.send(Turn {
                depth,
                assistant_turns,
            });
        }
        // Call through the trait object reference; `Arc<dyn Fn>` is not itself callable.
        let reply = (self.plan.as_ref())(depth, assistant_turns);
        Ok(reply)
    }
}

/// Count the delegation markers in a prompt; each nested delegation adds one.
fn delegation_depth(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|message| message.text().matches(DELEGATION_MARKER).count())
        .sum()
}

fn says(text: &str) -> Reply {
    Reply {
        message: Message::assistant(text),
        usage: Usage::default(),
    }
}

fn calls(tool: &str) -> Reply {
    Reply {
        message: Message::assistant_calls(None, vec![tool_call("call-1", tool)]),
        usage: Usage::default(),
    }
}

fn tool_call(id: &str, name: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        kind: "function".into(),
        function: FunctionCall {
            name: name.into(),
            arguments: "{}".into(),
        },
    }
}

// ---------------------------------------------------------------------------
// Test tools
// ---------------------------------------------------------------------------

/// Counts its own executions, so a test can prove a tool did *not* run.
struct CountingTool {
    name: &'static str,
    executions: Arc<AtomicUsize>,
    requires_approval: bool,
    /// A deliberate per-call latency, for tests that need a paced run.
    delay: Duration,
}

impl CountingTool {
    fn plain(name: &'static str) -> (Self, Arc<AtomicUsize>) {
        let tool = Self {
            name,
            executions: Arc::new(AtomicUsize::new(0)),
            requires_approval: false,
            delay: Duration::ZERO,
        };
        let executions = tool.executions.clone();
        (tool, executions)
    }

    /// A tool whose every call needs an approval decision.
    fn gated(name: &'static str) -> (Self, Arc<AtomicUsize>) {
        let tool = Self {
            name,
            executions: Arc::new(AtomicUsize::new(0)),
            requires_approval: true,
            delay: Duration::ZERO,
        };
        let executions = tool.executions.clone();
        (tool, executions)
    }

    /// A tool that paces the run so a deadline, not a token budget, is what stops it.
    fn slow(name: &'static str, delay: Duration) -> (Self, Arc<AtomicUsize>) {
        let tool = Self {
            name,
            executions: Arc::new(AtomicUsize::new(0)),
            requires_approval: false,
            delay,
        };
        let executions = tool.executions.clone();
        (tool, executions)
    }
}

impl Tool for CountingTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.name.into(),
            description: format!("test tool {}", self.name),
            parameters: json!({"type": "object", "properties": {}}),
        }
    }

    fn requires_approval(&self) -> bool {
        self.requires_approval
    }

    fn execute(&self, _context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        self.executions.fetch_add(1, Ordering::AcqRel);
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        Ok(ToolResult::ok(call, format!("{} ran", self.name)))
    }
}

/// Holds a child tool call open until the test opens the gate or the child is canceled.
///
/// The wait observes the tool's cancellation token and is bounded, so a failed
/// expectation can never leave a worker (and therefore a runtime thread pool) blocked
/// forever.
struct BlockingTool {
    started: Mutex<mpsc::Sender<()>>,
    gate: Arc<(Mutex<bool>, Condvar)>,
}

impl BlockingTool {
    fn new(started: mpsc::Sender<()>) -> Self {
        Self {
            started: Mutex::new(started),
            gate: Arc::new((Mutex::new(false), Condvar::new())),
        }
    }

    fn gate(&self) -> Arc<(Mutex<bool>, Condvar)> {
        self.gate.clone()
    }
}

impl Tool for BlockingTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "blocking".into(),
            description: "blocks until the test releases it".into(),
            parameters: json!({"type": "object", "properties": {}}),
        }
    }

    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let _ = self
            .started
            .lock()
            .expect("start channel poisoned")
            .send(());
        let (lock, signal) = &*self.gate;
        let mut open = lock.lock().expect("blocking gate poisoned");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !*open {
            if context.cancellation.is_cancelled() {
                return Err("blocking tool canceled before release".into());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("blocking tool was never released".into());
            }
            let (next, _) = signal
                .wait_timeout(open, remaining.min(Duration::from_millis(20)))
                .expect("blocking gate poisoned");
            open = next;
        }
        Ok(ToolResult::ok(call, "blocking tool released"))
    }
}

// ---------------------------------------------------------------------------
// Runtime helpers
// ---------------------------------------------------------------------------

fn new_runtime(config: AgentConfig, model: Arc<TestModel>, tools: &ToolRegistry) -> AgentRuntime {
    AgentRuntime::new(config, model, tools.clone())
}

/// Register `agent` as a root of `session` and keep its loop handle alive.
///
/// Creating the loop is what publishes the root preset the supervisor delegates from,
/// and setting the prompt is what the child inherits, so the handle must outlive the
/// dispatches of each test.
fn root(
    runtime: &AgentRuntime,
    session: &str,
    agent: &str,
    prompt: &str,
) -> (AgentLoop, ToolContext) {
    let mut handle = runtime.new_loop(session, agent, 0, true);
    handle.set_system_prompt(prompt);
    let context = runtime
        .subagent_context(session, agent)
        .expect("a registered root has a delegable context");
    (handle, context)
}

fn dispatch(
    runtime: &AgentRuntime,
    context: &ToolContext,
    task: &str,
    background: bool,
) -> Result<SubAgentSnapshot, String> {
    runtime.dispatch_subagent(
        context,
        DispatchRequest {
            task: task.into(),
            background,
            ..DispatchRequest::default()
        },
    )
}

fn dispatched(
    runtime: &AgentRuntime,
    context: &ToolContext,
    task: &str,
    background: bool,
) -> SubAgentSnapshot {
    dispatch(runtime, context, task, background)
        .unwrap_or_else(|error| panic!("dispatch of '{task}' failed: {error}"))
}

fn query_one(runtime: &AgentRuntime, session: &str, parent: &str, uid: &str) -> SubAgentSnapshot {
    let mut found = runtime
        .query_subagents(session, parent, Some(uid))
        .unwrap_or_else(|error| panic!("query of {uid} failed: {error}"));
    assert_eq!(
        found.len(),
        1,
        "a uid query answers with exactly one snapshot"
    );
    found.pop().expect("one snapshot")
}

fn query_all(runtime: &AgentRuntime, session: &str, parent: &str) -> Vec<SubAgentSnapshot> {
    runtime
        .query_subagents(session, parent, None)
        .unwrap_or_else(|error| panic!("listing children failed: {error}"))
}

fn pending_requests(snapshot: &SubAgentSnapshot) -> Vec<ApprovalRequest> {
    snapshot
        .approvals
        .iter()
        .filter(|request| request.status == ApprovalStatus::Pending)
        .cloned()
        .collect()
}

fn control_request(action: ControlAction) -> ControlRequest {
    ControlRequest {
        uid: None,
        action,
        defer_start: false,
        message: None,
        delivery: MessageDelivery::Inbox,
        approval_id: None,
        decision: None,
        reason: None,
    }
}

fn approval_decision(uid: &str, approval_id: &str, decision: ApprovalDecision) -> ControlRequest {
    ControlRequest {
        uid: Some(uid.into()),
        approval_id: Some(approval_id.into()),
        decision: Some(decision),
        ..control_request(ControlAction::Approval)
    }
}

fn message_request(uid: &str, message: &str) -> ControlRequest {
    ControlRequest {
        uid: Some(uid.into()),
        message: Some(message.into()),
        ..control_request(ControlAction::SendMessage)
    }
}

fn cancel_request(uid: &str) -> ControlRequest {
    ControlRequest {
        uid: Some(uid.into()),
        reason: Some("canceled by the test".into()),
        ..control_request(ControlAction::Cancel)
    }
}

fn reroll_request(uid: &str) -> ControlRequest {
    ControlRequest {
        uid: Some(uid.into()),
        ..control_request(ControlAction::Reroll)
    }
}

/// True when a single-target control call refused the request, either as an envelope
/// error or as a per-target error.
fn refused(outcome: &Result<Vec<ControlResult>, String>) -> bool {
    match outcome {
        Err(_) => true,
        Ok(results) => results.len() == 1 && results[0].error.is_some(),
    }
}

/// Bounded poll for state the test itself owns (a tool start flag, a released counter).
fn wait_until(mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    done()
}

/// Bounded wait on the documented read API for one background transition.
///
/// The supervisor's change signal is crate-private, so a test that must observe a
/// background child polls the public query path against a hard deadline and fails fast
/// when the child settles into a different terminal state.
fn await_snapshot(
    runtime: &AgentRuntime,
    session: &str,
    parent: &str,
    uid: &str,
    mut done: impl FnMut(&SubAgentSnapshot) -> bool,
) -> SubAgentSnapshot {
    let deadline = Instant::now() + WAIT;
    loop {
        let snapshot = query_one(runtime, session, parent, uid);
        let settled = matches!(
            snapshot.status,
            SubAgentStatus::Failure | SubAgentStatus::Canceled
        );
        assert!(
            !settled || done(&snapshot),
            "sub-agent {uid} settled as {:?} instead of the awaited state: {}",
            snapshot.status,
            snapshot.error.as_deref().unwrap_or("<no error>")
        );
        if done(&snapshot) {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "sub-agent {uid} never reached the awaited state; last snapshot: {snapshot:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn await_completed(
    runtime: &AgentRuntime,
    session: &str,
    parent: &str,
    uid: &str,
) -> SubAgentSnapshot {
    await_snapshot(runtime, session, parent, uid, |snapshot| {
        snapshot.status == SubAgentStatus::Completed
    })
}

/// Wait until every sub-agent worker of this runtime has released its slot.
///
/// Terminal task traffic is published from the worker before it drops its permit, so
/// once the counter is back to zero the inbox is safe to read.
fn settle(runtime: &AgentRuntime) {
    assert!(
        wait_until(|| runtime.active_subagent_count() == 0),
        "sub-agent slots were never released; {} workers still counted",
        runtime.active_subagent_count()
    );
}

// ---------------------------------------------------------------------------
// Inheritance and narrowing
// ---------------------------------------------------------------------------

#[test]
fn child_inherits_system_prompt_config_and_tool_whitelist() {
    let tools = ToolRegistry::new();
    let (echo, _echo_runs) = CountingTool::plain("echo");
    let (hidden, _hidden_runs) = CountingTool::plain("hidden");
    tools.register(echo);
    tools.register(hidden);

    let config = AgentConfig {
        model: "inherited-model".into(),
        ..AgentConfig::default()
    };
    let model = Arc::new(TestModel::new(|depth, _turns| {
        if depth == 0 {
            says("root answer")
        } else {
            says("child answer")
        }
    }));
    let runtime = new_runtime(config, model.clone(), &tools);
    let (_root, context) = root(&runtime, "session", "main", "ROOT SYSTEM PROMPT");

    let child = dispatch(&runtime, &context, "only the echo task", false)
        .expect("a foreground dispatch returns the finished snapshot");
    assert_eq!(child.status, SubAgentStatus::Completed);
    assert_eq!(child.session_id, "session");
    assert_eq!(child.parent_uid, "main");
    assert_eq!(child.task, "only the echo task");
    assert_eq!(
        child.model, "inherited-model",
        "the child runs on the inherited route"
    );

    let mut allowed = child.allowed_tools.clone();
    allowed.sort();
    assert_eq!(
        allowed,
        vec!["echo".to_string(), "hidden".to_string()],
        "an omitted allowlist inherits the parent's granted tools"
    );

    assert_eq!(
        child.approver,
        Some(Approver::Agent("main".into())),
        "the root default routes child tool approval to the parent"
    );

    // The root itself never ran a model turn: this was delegation, not a second run.
    assert_eq!(
        model.calls_at(0),
        0,
        "the root model was not asked anything"
    );
    let prompt = model.prompt(1, 0);
    let system = prompt.system();
    assert!(
        system.contains("ROOT SYSTEM PROMPT"),
        "the root preset is inherited: {system}"
    );
    assert!(
        system.contains(DELEGATION_MARKER),
        "the delegated marker is appended: {system}"
    );
    assert!(
        system.contains(&child.uid),
        "the marker names the child's own stable uid: {system}"
    );
    assert!(
        system.contains("main"),
        "the marker names the parent uid: {system}"
    );
    assert!(
        prompt.all_text().contains("only the echo task"),
        "the delegated task is the first turn: {}",
        prompt.all_text()
    );
}

#[test]
fn allowed_tools_narrowing_is_recursive_and_rejects_widening() {
    let tools = ToolRegistry::new();
    let (echo, _echo_runs) = CountingTool::plain("echo");
    let (hidden, _hidden_runs) = CountingTool::plain("hidden");
    tools.register(echo);
    tools.register(hidden);

    let model = Arc::new(TestModel::new(|_depth, _turns| says("done")));
    let runtime = new_runtime(AgentConfig::default(), model, &tools);
    let (_root, context) = root(&runtime, "session", "main", "root");

    let child = runtime
        .dispatch_subagent(
            &context,
            DispatchRequest {
                task: "narrowed".into(),
                allowed_tools: Some(vec!["echo".into()]),
                background: false,
                ..DispatchRequest::default()
            },
        )
        .expect("narrowing to a granted tool is allowed");
    assert_eq!(child.allowed_tools, vec!["echo".to_string()]);

    let child_context = runtime
        .subagent_context("session", &child.uid)
        .expect("a dispatched child is a registered parent");
    let widening = runtime.dispatch_subagent(
        &child_context,
        DispatchRequest {
            task: "widen".into(),
            allowed_tools: Some(vec!["hidden".into()]),
            background: false,
            ..DispatchRequest::default()
        },
    );
    assert!(
        widening.is_err(),
        "a grandchild cannot regain a tool its parent lost: {widening:?}"
    );

    let unknown = runtime.dispatch_subagent(
        &context,
        DispatchRequest {
            task: "unknown".into(),
            allowed_tools: Some(vec!["not-registered".into()]),
            background: false,
            ..DispatchRequest::default()
        },
    );
    assert!(
        unknown.is_err(),
        "an unregistered tool name is never a valid grant: {unknown:?}"
    );

    let grandchild = runtime
        .dispatch_subagent(
            &child_context,
            DispatchRequest {
                task: "inherit".into(),
                background: false,
                ..DispatchRequest::default()
            },
        )
        .expect("an omitted allowlist inherits the narrow parent set");
    assert_eq!(
        grandchild.allowed_tools,
        vec!["echo".to_string()],
        "narrowing is recursive and never widens on the way down"
    );
    assert_eq!(grandchild.parent_uid, child.uid);
    assert_eq!(
        query_all(&runtime, "session", "main").len(),
        1,
        "only direct children of the root are listed"
    );
}

#[test]
fn allowed_tools_are_enforced_at_tool_dispatch() {
    let tools = ToolRegistry::new();
    let (echo, echo_runs) = CountingTool::plain("echo");
    let (hidden, hidden_runs) = CountingTool::plain("hidden");
    tools.register(echo);
    tools.register(hidden);

    // Ask for the tool the child was denied; a schema listing is not a permission.
    let model = Arc::new(TestModel::new(|_depth, turns| {
        if turns == 0 {
            calls("hidden")
        } else {
            says("done")
        }
    }));
    let runtime = new_runtime(AgentConfig::default(), model.clone(), &tools);
    let (_root, context) = root(&runtime, "session", "main", "root");

    // The root that granted the allowlist keeps its own tools.
    let probe = ToolLoop::execute_one(&context, &tool_call("root-1", "hidden"));
    assert!(
        !probe.error,
        "the root still owns the tool it did not delegate: {}",
        probe.content
    );
    assert_eq!(
        hidden_runs.swap(0, Ordering::AcqRel),
        1,
        "the root call ran exactly once"
    );

    let child = runtime
        .dispatch_subagent(
            &context,
            DispatchRequest {
                task: "reach past the whitelist".into(),
                allowed_tools: Some(vec!["echo".into()]),
                background: false,
                ..DispatchRequest::default()
            },
        )
        .expect("dispatch succeeds; the refusal belongs to the tool call");
    assert_eq!(child.status, SubAgentStatus::Completed);
    assert_eq!(
        hidden_runs.load(Ordering::Acquire),
        0,
        "an unlisted tool must not execute for a narrowed child"
    );
    assert_eq!(
        echo_runs.load(Ordering::Acquire),
        0,
        "the child never asked for the permitted tool"
    );

    // Tool identity is structured metadata, not part of Message::text(). Check
    // the committed call/result pairing as well as the visible denial.
    let follow_up = model.prompt(1, 1);
    let denied_call = follow_up
        .messages
        .iter()
        .flat_map(|message| &message.tool_calls)
        .find(|call| call.function.name == "hidden")
        .expect("the refused tool call stays in the transcript");
    let denied_result = follow_up
        .messages
        .iter()
        .find(|message| {
            message.role == Role::Tool
                && message.tool_call_id.as_deref() == Some(denied_call.id.as_str())
        })
        .expect("the denied call has a matching tool result");
    assert_eq!(denied_result.name.as_deref(), Some("hidden"));
    assert!(
        denied_result.text().starts_with("ERROR:"),
        "the model sees a failed tool result, not a silent drop"
    );
}

#[test]
fn model_selection_requires_the_feature_flag_and_a_registered_route() {
    let tools = ToolRegistry::new();
    let model = Arc::new(TestModel::with_routes(&["fast"], |_depth, _turns| {
        says("done")
    }));

    // Default: the feature is off, so even a registered route is refused.
    let runtime = new_runtime(AgentConfig::default(), model.clone(), &tools);
    let (_root, context) = root(&runtime, "session", "main", "root");
    let disabled = runtime.dispatch_subagent(
        &context,
        DispatchRequest {
            task: "pick a route".into(),
            model: Some("fast".into()),
            background: false,
            ..DispatchRequest::default()
        },
    );
    assert!(
        disabled.is_err(),
        "model selection must be opted into: {disabled:?}"
    );
    assert!(
        runtime.tasks().is_empty(),
        "a refused dispatch never starts a task"
    );
    assert!(query_all(&runtime, "session", "main").is_empty());

    // Enabled, but the adapter registers no such route.
    let enabled = AgentConfig {
        subagent_model_selection: true,
        ..AgentConfig::default()
    };
    let runtime = new_runtime(enabled.clone(), model.clone(), &tools);
    let (_root, context) = root(&runtime, "session", "main", "root");
    let unknown = dispatch_with_route(&runtime, &context, "ghost");
    assert!(
        unknown.is_err(),
        "an unregistered route is refused even with the feature on: {unknown:?}"
    );
    assert!(runtime.tasks().is_empty());

    // Enabled, and the route really is registered.
    let selected =
        dispatch_with_route(&runtime, &context, "fast").expect("a registered route is selectable");
    assert_eq!(selected.model, "fast");
    assert_eq!(selected.status, SubAgentStatus::Completed);

    // A model adapter that exposes nothing cannot be talked into a route.
    let bare = Arc::new(TestModel::new(|_depth, _turns| says("done")));
    let runtime = new_runtime(enabled, bare, &tools);
    let (_root, context) = root(&runtime, "session", "main", "root");
    let empty = dispatch_with_route(&runtime, &context, "fast");
    assert!(
        empty.is_err(),
        "an empty route registry disables overrides: {empty:?}"
    );
}

fn dispatch_with_route(
    runtime: &AgentRuntime,
    context: &ToolContext,
    route: &str,
) -> Result<SubAgentSnapshot, String> {
    runtime.dispatch_subagent(
        context,
        DispatchRequest {
            task: "route the child".into(),
            model: Some(route.into()),
            background: false,
            ..DispatchRequest::default()
        },
    )
}

#[test]
fn tool_approval_is_inherited_and_can_be_disabled() {
    let tools = ToolRegistry::new();
    let (gated, gated_runs) = CountingTool::gated("gated");
    tools.register(gated);

    let config = AgentConfig {
        subagent_tool_approval: false,
        ..AgentConfig::default()
    };
    let model = Arc::new(TestModel::new(|_depth, _turns| says("done")));
    let runtime = new_runtime(config, model, &tools);
    let (_root, context) = root(&runtime, "session", "main", "root");

    let child = dispatched(&runtime, &context, "no approvals here", false);
    assert_eq!(child.status, SubAgentStatus::Completed);
    assert_eq!(
        child.approver, None,
        "a disabled approval policy leaves no approver to route to"
    );

    let explicit = runtime.dispatch_subagent(
        &context,
        DispatchRequest {
            task: "ask anyway".into(),
            approver: Some("parent".into()),
            background: false,
            ..DispatchRequest::default()
        },
    );
    assert!(
        explicit.is_err(),
        "an approver cannot be requested when the policy is off: {explicit:?}"
    );

    // The child inherited the same policy, so it cannot re-enable approvals either.
    let child_context = runtime
        .subagent_context("session", &child.uid)
        .expect("child context");
    let inherited = runtime.dispatch_subagent(
        &child_context,
        DispatchRequest {
            task: "grandchild asks".into(),
            approver: Some("parent".into()),
            background: false,
            ..DispatchRequest::default()
        },
    );
    assert!(
        inherited.is_err(),
        "the disabled policy is inherited by descendants: {inherited:?}"
    );
    assert_eq!(
        gated_runs.load(Ordering::Acquire),
        0,
        "no gated tool was ever reached by these dispatches"
    );
}

// ---------------------------------------------------------------------------
// Approval actors
// ---------------------------------------------------------------------------

/// Dispatch defaults to background: an omitted `background` argument must hand the
/// caller an in-flight snapshot instead of blocking it on the child's work.
#[test]
fn dispatch_defaults_to_background() {
    let tools = ToolRegistry::new();
    let (started, observed) = mpsc::channel();
    let blocking = BlockingTool::new(started);
    let gate = blocking.gate();
    tools.register(blocking);

    let model = Arc::new(TestModel::new(|_depth, _turns| calls("blocking")));
    let runtime = new_runtime(AgentConfig::default(), model, &tools);
    let (_root, context) = root(&runtime, "session", "main", "root");

    assert!(
        DispatchRequest::default().background,
        "the protocol default is background"
    );

    let child = runtime
        .dispatch_subagent(
            &context,
            DispatchRequest {
                task: "hold".into(),
                ..DispatchRequest::default()
            },
        )
        .expect("a default dispatch returns an in-flight snapshot");
    assert_eq!(
        child.status,
        SubAgentStatus::InPending,
        "the caller was not blocked until the child finished"
    );
    observed.recv_timeout(WAIT).expect("the child started");

    let canceled = runtime
        .control_subagents("session", "main", cancel_request(&child.uid))
        .expect("a cancel is a valid control call");
    assert!(canceled[0].error.is_none(), "{canceled:?}");
    assert_eq!(
        query_one(&runtime, "session", "main", &child.uid).status,
        SubAgentStatus::Canceled
    );
    runtime.cancel_all_subagents();
    let (lock, signal) = &*gate;
    *lock.lock().expect("blocking gate poisoned") = true;
    signal.notify_all();
}

#[test]
fn parent_approval_releases_a_foreground_approval_boundary() {
    let tools = ToolRegistry::new();
    let (gated, gated_runs) = CountingTool::gated("gated");
    tools.register(gated);

    let (notify, observed) = mpsc::channel();
    let model = Arc::new(TestModel::notified(
        |depth, turns| match (depth, turns) {
            (1, 0) => calls("gated"),
            (1, _) => says("child finished after approval"),
            _ => says("root answer"),
        },
        notify,
    ));
    let runtime = new_runtime(AgentConfig::default(), model.clone(), &tools);
    let (_root, context) = root(&runtime, "session", "main", "root prompt");

    // The foreground dispatch must yield at the approval boundary instead of blocking
    // the parent that has to make the decision.
    let child = dispatched(&runtime, &context, "needs approval", false);
    assert_eq!(
        child.status,
        SubAgentStatus::InPending,
        "a pending approval is a boundary, not a result"
    );

    let requests = pending_requests(&child);
    assert_eq!(requests.len(), 1, "one typed request is queued");
    let request = requests[0].clone();
    assert_eq!(request.uid, child.uid);
    assert_eq!(request.session_id, "session");
    assert_eq!(request.tool_name, "gated");
    assert_eq!(request.status, ApprovalStatus::Pending);
    assert_eq!(request.approver, Approver::Agent("main".into()));
    assert_eq!(
        request.task_uid, child.task_uid,
        "the request carries the execution record it belongs to"
    );
    assert_eq!(
        gated_runs.load(Ordering::Acquire),
        0,
        "nothing runs before the decision"
    );

    let first = observed
        .try_recv()
        .expect("the child's tool-calling turn is already recorded");
    assert_eq!(
        first,
        Turn {
            depth: 1,
            assistant_turns: 0
        }
    );
    assert!(
        observed.try_recv().is_err(),
        "a child waiting on a decision must not take another model turn"
    );

    // The stable uid is not a capability: neither the child nor an unrelated agent may
    // answer a request assigned to the parent.
    for actor in [child.uid.as_str(), "another-agent"] {
        let attempt = runtime.control_subagents(
            "session",
            actor,
            approval_decision(&child.uid, &request.id, ApprovalDecision::Approve),
        );
        assert!(
            refused(&attempt),
            "{actor} must not decide an approval assigned to the parent: {attempt:?}"
        );
    }
    assert_eq!(
        pending_requests(&query_one(&runtime, "session", "main", &child.uid)).len(),
        1,
        "a refused attempt leaves the request pending"
    );
    assert_eq!(gated_runs.load(Ordering::Acquire), 0);

    let approved = runtime
        .control_subagents(
            "session",
            "main",
            approval_decision(&child.uid, &request.id, ApprovalDecision::Approve),
        )
        .expect("the parent's control envelope is accepted");
    assert_eq!(approved.len(), 1);
    assert!(
        approved[0].error.is_none(),
        "the parent owns this request: {approved:?}"
    );

    let done = await_completed(&runtime, "session", "main", &child.uid);
    assert_eq!(done.status, SubAgentStatus::Completed);
    assert!(done.output.contains("child finished after approval"));
    assert_eq!(
        gated_runs.load(Ordering::Acquire),
        1,
        "the approved tool ran exactly once"
    );
    let decided = done
        .approvals
        .iter()
        .find(|approval| approval.id == request.id)
        .expect("the decision stays in the record");
    assert_eq!(decided.status, ApprovalStatus::Approved);

    let second = model.prompt(1, 1);
    assert!(
        second.all_text().contains("gated ran"),
        "the committed tool output is replayed to the child: {}",
        second.all_text()
    );

    // Yielding at the boundary opted this round into ordinary inbox delivery.
    settle(&runtime);
    let messages = runtime.inbox().pending_messages_for("session", "main");
    assert_eq!(
        messages.len(),
        1,
        "one completion message for one round: {messages:?}"
    );
    assert_eq!(
        Some(messages[0].uid.clone()),
        done.task_uid,
        "the message is addressed by the round's task uid"
    );
    assert_eq!(messages[0].status, TaskState::Completed);
}

#[test]
fn approval_denial_keeps_the_child_alive_without_running_the_tool() {
    let tools = ToolRegistry::new();
    let (gated, gated_runs) = CountingTool::gated("gated");
    tools.register(gated);

    let model = Arc::new(TestModel::new(|depth, turns| match (depth, turns) {
        (1, 0) => calls("gated"),
        (1, _) => says("child finished after denial"),
        _ => says("root answer"),
    }));
    let runtime = new_runtime(AgentConfig::default(), model.clone(), &tools);
    let (_root, context) = root(&runtime, "session", "main", "root prompt");

    let child = dispatched(&runtime, &context, "needs approval", false);
    let requests = pending_requests(&child);
    assert_eq!(requests.len(), 1);
    let request = requests[0].clone();

    let denied = runtime
        .control_subagents(
            "session",
            "main",
            ControlRequest {
                reason: Some("denied by the test".into()),
                ..approval_decision(&child.uid, &request.id, ApprovalDecision::Deny)
            },
        )
        .expect("a deny is a valid decision");
    assert!(
        denied[0].error.is_none(),
        "denying is never an error: {denied:?}"
    );

    let done = await_completed(&runtime, "session", "main", &child.uid);
    assert_eq!(
        done.status,
        SubAgentStatus::Completed,
        "a denied tool is a tool failure, not a conversation failure"
    );
    assert_eq!(
        gated_runs.load(Ordering::Acquire),
        0,
        "a denied tool never executes"
    );
    let decided = done
        .approvals
        .iter()
        .find(|approval| approval.id == request.id)
        .expect("the decision stays in the record");
    assert_eq!(decided.status, ApprovalStatus::Denied);
    assert!(
        decided
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("denied by the test")),
        "the denial reason is recorded: {:?}",
        decided.reason
    );

    let second = model.prompt(1, 1);
    let transcript = second.all_text();
    assert!(
        transcript.contains("denied"),
        "the child is told why the tool did not run: {transcript}"
    );
}

#[test]
fn user_approval_only_answers_the_lane_that_owns_it() {
    let tools = ToolRegistry::new();
    let (gated, gated_runs) = CountingTool::gated("gated");
    tools.register(gated);

    let model = Arc::new(TestModel::new(|depth, turns| match (depth, turns) {
        (1, 0) => calls("gated"),
        (1, _) => says("child finished for the user"),
        _ => says("root answer"),
    }));
    let runtime = new_runtime(AgentConfig::default(), model, &tools);
    let (_root, context) = root(&runtime, "session", "main", "root prompt");

    let child = runtime
        .dispatch_subagent(
            &context,
            DispatchRequest {
                task: "needs the user".into(),
                approver: Some("user".into()),
                background: false,
                ..DispatchRequest::default()
            },
        )
        .expect("dispatching to the user lane is allowed");
    let requests = pending_requests(&child);
    assert_eq!(requests.len(), 1);
    let request = requests[0].clone();
    assert_eq!(
        request.approver,
        Approver::User,
        "the request is addressed to the host user"
    );

    // The model-facing lane cannot produce a user decision, not even from the parent
    // that dispatched the child, and not from the child itself.
    for actor in ["main", child.uid.as_str()] {
        let forged = runtime.control_subagents(
            "session",
            actor,
            approval_decision(&child.uid, &request.id, ApprovalDecision::Approve),
        );
        assert!(
            refused(&forged),
            "{actor} must not answer a user approval through the agent lane: {forged:?}"
        );
    }
    assert_eq!(
        pending_requests(&query_one(&runtime, "session", "main", &child.uid)).len(),
        1,
        "the forged attempts leave the request pending"
    );
    assert_eq!(gated_runs.load(Ordering::Acquire), 0);

    // The trusted host lane decides it, still scoped to the child's parent.
    let host = runtime
        .control_subagents_as_user(
            "session",
            "main",
            approval_decision(&child.uid, &request.id, ApprovalDecision::Approve),
        )
        .expect("the host lane accepts the envelope");
    assert!(
        host[0].error.is_none(),
        "the host user owns this request: {host:?}"
    );
    let done = await_completed(&runtime, "session", "main", &child.uid);
    assert_eq!(done.status, SubAgentStatus::Completed);
    assert_eq!(gated_runs.load(Ordering::Acquire), 1);

    // The reverse direction is refused too: the user lane may not answer a request that
    // belongs to an agent.
    let second = dispatched(&runtime, &context, "needs the parent", false);
    let second_requests = pending_requests(&second);
    assert_eq!(second_requests.len(), 1);
    assert_eq!(
        second_requests[0].approver,
        Approver::Agent("main".into()),
        "the default approver is the dispatching parent"
    );
    let wrong_lane = runtime.control_subagents_as_user(
        "session",
        "main",
        approval_decision(
            &second.uid,
            &second_requests[0].id,
            ApprovalDecision::Approve,
        ),
    );
    assert!(
        refused(&wrong_lane),
        "the user lane must not decide an agent-assigned request: {wrong_lane:?}"
    );
    assert_eq!(
        pending_requests(&query_one(&runtime, "session", "main", &second.uid)).len(),
        1
    );

    let own_lane = runtime
        .control_subagents(
            "session",
            "main",
            approval_decision(
                &second.uid,
                &second_requests[0].id,
                ApprovalDecision::Approve,
            ),
        )
        .expect("the agent lane takes the envelope");
    assert!(own_lane[0].error.is_none(), "{own_lane:?}");
    await_completed(&runtime, "session", "main", &second.uid);
}

#[test]
fn ancestor_assigned_approval_excludes_the_direct_parent() {
    let tools = ToolRegistry::new();
    let (gated, gated_runs) = CountingTool::gated("gated");
    tools.register(gated);

    let model = Arc::new(TestModel::new(|depth, turns| match (depth, turns) {
        (2, 0) => calls("gated"),
        (2, _) => says("grandchild finished"),
        (1, _) => says("child finished"),
        _ => says("root answer"),
    }));
    let runtime = new_runtime(AgentConfig::default(), model, &tools);
    let (_root, context) = root(&runtime, "session", "main", "root prompt");

    let child = dispatched(&runtime, &context, "child of the chain", false);
    assert_eq!(child.status, SubAgentStatus::Completed);
    let child_context = runtime
        .subagent_context("session", &child.uid)
        .expect("a completed child is still a registered parent");

    let grandchild = runtime
        .dispatch_subagent(
            &child_context,
            DispatchRequest {
                task: "needs an ancestor".into(),
                approver: Some("main".into()),
                background: false,
                ..DispatchRequest::default()
            },
        )
        .expect("an ancestor uid is an allowed approver");
    assert_eq!(grandchild.parent_uid, child.uid);
    assert_eq!(
        grandchild.approver,
        Some(Approver::Agent("main".into())),
        "the request is addressed to the assigned ancestor"
    );
    assert_eq!(grandchild.status, SubAgentStatus::InPending);

    let requests = pending_requests(&grandchild);
    assert_eq!(requests.len(), 1);
    let request = requests[0].clone();

    // Only direct children are visible, even though the ancestor can decide for a
    // grandchild through the approval exception.
    assert_eq!(
        query_all(&runtime, "session", "main").len(),
        1,
        "the root lists its direct child only"
    );
    assert_eq!(query_all(&runtime, "session", &child.uid).len(), 1);

    let parent_attempt = runtime.control_subagents(
        "session",
        &child.uid,
        approval_decision(&grandchild.uid, &request.id, ApprovalDecision::Approve),
    );
    assert!(
        refused(&parent_attempt),
        "the direct parent is not the assigned approver: {parent_attempt:?}"
    );
    assert_eq!(gated_runs.load(Ordering::Acquire), 0);

    let ancestor = runtime
        .control_subagents(
            "session",
            "main",
            approval_decision(&grandchild.uid, &request.id, ApprovalDecision::Approve),
        )
        .expect("the ancestor's envelope is accepted");
    assert!(
        ancestor[0].error.is_none(),
        "the approval exception admits the assigned ancestor: {ancestor:?}"
    );

    // Read the grandchild through its own parent, not through the root.
    let done = await_completed(&runtime, "session", &child.uid, &grandchild.uid);
    assert_eq!(done.status, SubAgentStatus::Completed);
    assert_eq!(gated_runs.load(Ordering::Acquire), 1);
    assert_eq!(
        query_all(&runtime, "session", "main").len(),
        1,
        "the grandchild never appears as a direct child of the root"
    );
}

#[test]
fn canceling_a_child_closes_its_pending_approval() {
    let tools = ToolRegistry::new();
    let (gated, gated_runs) = CountingTool::gated("gated");
    tools.register(gated);

    let model = Arc::new(TestModel::new(|depth, turns| match (depth, turns) {
        (1, 0) => calls("gated"),
        (1, _) => says("unreachable"),
        _ => says("root answer"),
    }));
    let runtime = new_runtime(AgentConfig::default(), model.clone(), &tools);
    let (_root, context) = root(&runtime, "session", "main", "root prompt");

    let child = dispatched(&runtime, &context, "wait forever", false);
    let requests = pending_requests(&child);
    assert_eq!(requests.len(), 1);

    let canceled = runtime
        .control_subagents("session", "main", cancel_request(&child.uid))
        .expect("a cancel is a valid control call");
    assert_eq!(canceled.len(), 1);
    assert!(
        canceled[0].error.is_none(),
        "canceling a pending child succeeds: {canceled:?}"
    );
    assert_eq!(canceled[0].status, SubAgentStatus::Canceled);

    let after = query_one(&runtime, "session", "main", &child.uid);
    assert_eq!(after.status, SubAgentStatus::Canceled);
    assert_eq!(
        pending_requests(&after).len(),
        0,
        "a canceled conversation cannot keep a live request"
    );
    assert!(
        after
            .approvals
            .iter()
            .all(|approval| approval.status == ApprovalStatus::Canceled),
        "every open request is closed as canceled: {:?}",
        after.approvals
    );
    assert!(
        after
            .error
            .as_deref()
            .is_some_and(|error| error.contains("canceled by the test")),
        "the cancellation reason is kept: {:?}",
        after.error
    );
    assert_eq!(
        gated_runs.load(Ordering::Acquire),
        0,
        "a canceled approval never executes the tool"
    );
    assert_eq!(
        model.calls_at(1),
        1,
        "a canceled child takes no further model turn"
    );
}

// ---------------------------------------------------------------------------
// Continuation, limits, reroll
// ---------------------------------------------------------------------------

#[test]
fn completed_child_continues_under_one_uid_with_distinct_task_records() {
    let tools = ToolRegistry::new();
    let model = Arc::new(TestModel::new(|depth, turns| match (depth, turns) {
        (1, 0) => says("first answer"),
        (1, _) => says("second answer"),
        _ => says("root answer"),
    }));
    let runtime = new_runtime(AgentConfig::default(), model, &tools);
    let (_root, context) = root(&runtime, "session", "main", "root");

    let first = dispatched(&runtime, &context, "first round", true);
    let first_task = first
        .task_uid
        .clone()
        .expect("a background round has an execution record");
    let completed = await_completed(&runtime, "session", "main", &first.uid);
    assert_eq!(completed.task_uids, vec![first_task.clone()]);
    settle(&runtime);

    // One ordinary inbox message per task uid, carrying the stable agent uid.
    let messages = runtime.inbox().pending_messages_for("session", "main");
    assert_eq!(
        messages.len(),
        1,
        "one round, one completion message: {messages:?}"
    );
    assert_eq!(messages[0].uid, first_task);
    assert_eq!(messages[0].status, TaskState::Completed);
    assert!(
        messages[0].content.contains(&completed.uid),
        "the completion message names the stable agent uid, not only the task uid: {}",
        messages[0].content
    );
    assert!(
        messages[0].content.contains("first answer"),
        "the message carries the round output: {}",
        messages[0].content
    );

    let first_record = runtime
        .tasks()
        .get(&first_task)
        .expect("the first execution record exists");
    assert_eq!(first_record.kind, TaskKind::SubAgent);
    assert_eq!(
        first_record.mode,
        TaskMode::Poll,
        "managed execution is always a poll task"
    );
    assert_eq!(first_record.parent_agent_id, "main");
    assert_eq!(first_record.state, TaskState::Completed);

    // A new message continues the same conversation as a new immutable round.
    let continued = runtime
        .control_subagents(
            "session",
            "main",
            message_request(&first.uid, "second round"),
        )
        .expect("sending to a completed child is allowed");
    assert!(
        continued[0].error.is_none(),
        "a completed child accepts a message: {continued:?}"
    );
    assert!(
        continued[0].new_uid.is_none(),
        "a continuation is not a reroll"
    );

    let resumed = await_snapshot(&runtime, "session", "main", &first.uid, |snapshot| {
        snapshot.status == SubAgentStatus::Completed
            && snapshot.task_uid.as_deref() != Some(first_task.as_str())
    });
    assert_eq!(
        resumed.uid, first.uid,
        "the conversation keeps its stable uid"
    );
    assert_eq!(resumed.round, 2);
    assert!(resumed.output.contains("second answer"));
    let second_task = resumed
        .task_uid
        .clone()
        .expect("the resumed round has its own record");
    assert_eq!(
        resumed.task_uids,
        vec![first_task.clone(), second_task.clone()],
        "both rounds stay attached to one conversation"
    );

    // The earlier round is immutable history, not a slot that gets rewritten.
    let first_again = runtime
        .tasks()
        .get(&first_task)
        .expect("the first record survives the continuation");
    assert_eq!(first_again.state, TaskState::Completed);
    assert_eq!(first_again.result, first_record.result);
    assert_eq!(first_again.revision, first_record.revision);
    assert_eq!(
        first_again.updated_at_millis, first_record.updated_at_millis,
        "a finished record is never touched again"
    );

    settle(&runtime);
    let messages = runtime.inbox().pending_messages_for("session", "main");
    assert_eq!(
        messages.len(),
        1,
        "an unread result is replaced by the next completed round: {messages:?}"
    );
    assert_eq!(
        messages[0].uid, second_task,
        "the surviving message is addressed by the newest round's task uid"
    );
    assert!(
        messages[0].content.contains("second answer"),
        "the replacement carries the newest output: {messages:?}"
    );
    assert!(
        !messages[0].content.contains("first answer"),
        "the superseded round is not merged into the replacement: {messages:?}"
    );

    // The superseded round is still readable through its own task uid even though its
    // inbox message was replaced.
    assert_eq!(
        runtime.tasks().get(&first_task).map(|task| task.result),
        Some("first answer".to_string()),
        "each round keeps its own queryable result"
    );

    // A foreground round is answered inline, so it must not also claim inbox space.
    let inline = dispatched(&runtime, &context, "inline round", false);
    assert_eq!(inline.status, SubAgentStatus::Completed);
    settle(&runtime);
    assert_eq!(
        runtime
            .inbox()
            .pending_messages_for("session", "main")
            .len(),
        1,
        "a foreground answer is returned inline, not duplicated into the inbox"
    );
    let inline_task = inline
        .task_uid
        .clone()
        .expect("the inline round still has a record");
    assert!(
        runtime.inbox().latest(&inline_task).is_some(),
        "the poll snapshot of an inline round stays pullable"
    );
    assert_eq!(
        runtime.tasks().get(&inline_task).map(|task| task.mode),
        Some(TaskMode::Poll)
    );
}

/// Contract: the ordinary completion message a parent receives names the *stable agent
/// uid* as well as the internal task uid, so a finished round can be mapped back to the
/// conversation that produced it.
#[test]
fn completion_message_names_the_stable_agent_uid() {
    let tools = ToolRegistry::new();
    let model = Arc::new(TestModel::new(|_depth, _turns| says("round output")));
    let runtime = new_runtime(AgentConfig::default(), model, &tools);
    let (_root, context) = root(&runtime, "session", "main", "root");

    let child = dispatched(&runtime, &context, "background round", true);
    let task_uid = child.task_uid.clone().expect("task record");
    let completed = await_completed(&runtime, "session", "main", &child.uid);
    settle(&runtime);

    let messages = runtime.inbox().pending_messages_for("session", "main");
    assert_eq!(
        messages.len(),
        1,
        "one terminal message per task uid: {messages:?}"
    );
    assert_eq!(
        messages[0].uid, task_uid,
        "the message is addressed by the task uid"
    );
    assert_eq!(
        messages[0].agent_id, "main",
        "the message is delivered to the dispatching parent"
    );
    assert!(
        messages[0].content.contains("round output"),
        "the message carries the round result: {}",
        messages[0].content
    );
    assert!(
        messages[0].content.contains(&completed.uid),
        "the message names the stable agent uid, not only the task uid: {}",
        messages[0].content
    );
}

#[test]
fn max_steps_failure_releases_slots_and_marks_the_task_failed() {
    let tools = ToolRegistry::new();
    let (ping, ping_runs) = CountingTool::plain("ping");
    tools.register(ping);

    let config = AgentConfig {
        max_steps: 3,
        ..AgentConfig::default()
    };
    // Never answer: the child keeps calling a tool until the step budget ends.
    let model = Arc::new(TestModel::new(|_depth, _turns| calls("ping")));
    let runtime = new_runtime(config, model, &tools);
    let (_root, context) = root(&runtime, "session", "main", "root");

    let child = dispatched(&runtime, &context, "spin", false);
    assert_eq!(
        child.status,
        SubAgentStatus::Failure,
        "a step limit is a failure, not a completion"
    );
    assert!(
        child
            .error
            .as_deref()
            .is_some_and(|error| error.contains("step limit")),
        "the failure names the limit: {:?}",
        child.error
    );
    assert_eq!(
        ping_runs.load(Ordering::Acquire),
        3,
        "one tool call per step and no more"
    );

    let task_uid = child
        .task_uid
        .clone()
        .expect("a failed round keeps its execution record");
    let record = runtime.tasks().get(&task_uid).expect("task record");
    assert_eq!(record.state, TaskState::Failed);
    assert_eq!(record.parent_agent_id, "main");
    assert!(
        record
            .error
            .as_deref()
            .is_some_and(|error| error.contains("step limit")),
        "the task record carries the reason: {:?}",
        record.error
    );

    // The slot is held until the worker exits, then released.
    settle(&runtime);
    assert_eq!(runtime.active_subagent_count(), 0);
    assert!(
        runtime.tasks().unfinished("session").is_empty(),
        "no unfinished task survives a terminal round"
    );
}

#[test]
fn subagent_timeout_bounds_the_whole_run_and_maps_to_failure() {
    let tools = ToolRegistry::new();
    // A paced tool keeps the transcript small, so the deadline is what stops the run.
    let (ping, ping_runs) = CountingTool::slow("ping", Duration::from_millis(2));
    tools.register(ping);

    // A step budget that cannot run out before the runtime deadline does.
    let config = AgentConfig {
        max_steps: 10_000,
        subagent_timeout_millis: 200,
        ..AgentConfig::default()
    };
    let model = Arc::new(TestModel::new(|_depth, _turns| calls("ping")));
    let runtime = new_runtime(config, model, &tools);
    let (_root, context) = root(&runtime, "session", "main", "root");

    let started = Instant::now();
    let child = dispatched(&runtime, &context, "spin past the deadline", false);
    assert_eq!(
        child.status,
        SubAgentStatus::Failure,
        "a timed-out child fails; it is not reported as a cancellation"
    );
    assert!(
        child
            .error
            .as_deref()
            .is_some_and(|error| error.contains("timed out")),
        "the failure names the deadline: {:?}",
        child.error
    );
    assert!(
        ping_runs.load(Ordering::Acquire) > 0,
        "the run really executed steps before the deadline"
    );
    assert!(
        started.elapsed() < WAIT,
        "the timeout bounds the whole run, not only a single step"
    );

    let task_uid = child.task_uid.clone().expect("task record");
    assert_eq!(
        runtime.tasks().get(&task_uid).map(|task| task.state),
        Some(TaskState::Failed),
        "the execution record mirrors the failure"
    );
    settle(&runtime);

    let deferred = runtime
        .control_subagents_as_user(
            "session",
            "main",
            ControlRequest {
                defer_start: true,
                ..reroll_request(&child.uid)
            },
        )
        .expect("a trusted host can defer a failed-child reroll");
    let new_uid = deferred[0]
        .new_uid
        .as_deref()
        .expect("deferred reroll returns its replacement uid");
    let replacement = query_one(&runtime, "session", "main", new_uid);
    assert_eq!(replacement.status, SubAgentStatus::InPending);
    assert_eq!(replacement.round, 0);
    assert!(replacement.task_uid.is_none());
}

#[test]
fn reroll_rejects_completed_and_missing_uids() {
    let tools = ToolRegistry::new();
    let model = Arc::new(TestModel::new(|_depth, _turns| says("done")));
    let runtime = new_runtime(AgentConfig::default(), model, &tools);
    let (_root, context) = root(&runtime, "session", "main", "root");

    let child = dispatched(&runtime, &context, "finish", false);
    assert_eq!(child.status, SubAgentStatus::Completed);
    let task_uid = child.task_uid.clone().expect("task record");

    let completed = runtime
        .control_subagents("session", "main", reroll_request(&child.uid))
        .expect("the envelope is well formed");
    assert_eq!(completed.len(), 1);
    assert!(
        completed[0]
            .error
            .as_deref()
            .is_some_and(|error| error.contains("Completed")),
        "a completed conversation must be continued, not rerolled: {completed:?}"
    );
    assert!(completed[0].new_uid.is_none());
    assert_eq!(
        completed[0].status,
        SubAgentStatus::Completed,
        "the refused source is untouched"
    );
    assert_eq!(
        query_all(&runtime, "session", "main").len(),
        1,
        "a refused reroll adds no agent"
    );
    assert_eq!(
        runtime.tasks().get(&task_uid).map(|task| task.state),
        Some(TaskState::Completed)
    );

    // Reroll is one explicit uid; a batch form is refused outright.
    let batch =
        runtime.control_subagents("session", "main", control_request(ControlAction::Reroll));
    assert!(batch.is_err(), "batch reroll is disabled: {batch:?}");

    let missing =
        runtime.control_subagents("session", "main", reroll_request("agent-does-not-exist"));
    assert!(
        missing.is_err(),
        "an unknown uid cannot be rerolled: {missing:?}"
    );
    assert_eq!(query_all(&runtime, "session", "main").len(), 1);
}

#[test]
fn deferred_reroll_is_restricted_to_the_trusted_host() {
    let tools = ToolRegistry::new();
    let model = Arc::new(TestModel::new(|_depth, _turns| says("done")));
    let runtime = new_runtime(AgentConfig::default(), model, &tools);
    let mut request = reroll_request("source-agent");
    request.defer_start = true;

    let error = runtime
        .control_subagents("session", "main", request)
        .expect_err("model-facing callers cannot defer a reroll worker");
    assert!(error.contains("trusted host"), "{error}");
}

#[test]
fn reroll_keeps_the_source_record_and_restarts_from_the_committed_transcript() {
    let tools = ToolRegistry::new();
    let (started, observed) = mpsc::channel();
    let blocking = BlockingTool::new(started);
    let gate = blocking.gate();
    tools.register(blocking);

    let model = Arc::new(TestModel::new(|depth, turns| match (depth, turns) {
        (1, 0) => calls("blocking"),
        (1, _) => says("rerolled child finished"),
        _ => says("root answer"),
    }));
    let runtime = new_runtime(AgentConfig::default(), model.clone(), &tools);
    let (_root, context) = root(&runtime, "session", "main", "root prompt");

    let child = dispatched(&runtime, &context, "hold the tool open", true);
    assert_eq!(child.status, SubAgentStatus::InPending);
    // The tool really is running, so reroll has to wait for its side effect to exit.
    observed
        .recv_timeout(WAIT)
        .expect("the blocking tool started");
    let source_task = query_one(&runtime, "session", "main", &child.uid)
        .task_uid
        .expect("the running round has a record");

    let outcome = runtime
        .control_subagents("session", "main", reroll_request(&child.uid))
        .expect("reroll accepts a single uid");
    assert_eq!(outcome.len(), 1);
    assert!(
        outcome[0].error.is_none(),
        "reroll waits for the source tools to exit rather than failing: {outcome:?}"
    );
    let new_uid = outcome[0]
        .new_uid
        .clone()
        .expect("reroll reports the new stable uid");
    assert_ne!(new_uid, child.uid, "reroll is a new agent, not a reuse");

    let source = query_one(&runtime, "session", "main", &child.uid);
    assert_eq!(
        source.status,
        SubAgentStatus::Canceled,
        "the source is canceled, not deleted"
    );
    assert_eq!(
        source.task_uid.as_deref(),
        Some(source_task.as_str()),
        "the source keeps its own execution record"
    );
    let source_record = runtime
        .tasks()
        .get(&source_task)
        .expect("the source task record survives");
    assert_eq!(
        source_record.state,
        TaskState::Cancelled,
        "the canceled round is recorded as such"
    );

    let rerolled = await_completed(&runtime, "session", "main", &new_uid);
    assert_eq!(rerolled.reroll_of.as_deref(), Some(child.uid.as_str()));
    assert_eq!(rerolled.parent_uid, "main");
    assert_eq!(rerolled.status, SubAgentStatus::Completed);
    assert_eq!(
        rerolled.task_uids.len(),
        1,
        "the rerolled conversation starts with one fresh round"
    );
    assert_ne!(
        rerolled.task_uid.as_deref(),
        Some(source_task.as_str()),
        "the rerolled round is a new task record"
    );

    // The restarted conversation keeps the committed transcript but its new identity.
    let prompt = model.prompt(1, 1);
    let system = prompt.system();
    assert!(
        prompt.all_text().contains("hold the tool open"),
        "the committed task text is carried over: {}",
        prompt.all_text()
    );
    assert!(
        system.contains(&format!("Sub-agent UID: {new_uid}")),
        "the rerolled prompt names the new uid: {system}"
    );
    assert!(
        !system.contains(&format!("Sub-agent UID: {}", child.uid)),
        "the source identity is replaced in the delegation marker: {system}"
    );

    // Nothing rewinds the source, so both records stay visible to the parent.
    assert_eq!(query_all(&runtime, "session", "main").len(), 2);
    let (lock, signal) = &*gate;
    *lock.lock().expect("blocking gate poisoned") = true;
    signal.notify_all();
}

// ---------------------------------------------------------------------------
// Cancellation scoping
// ---------------------------------------------------------------------------

#[test]
fn cancellation_is_recursive_but_never_crosses_a_sibling_or_a_session() {
    let tools = ToolRegistry::new();
    let (started, observed) = mpsc::channel();
    let blocking = BlockingTool::new(started);
    let gate = blocking.gate();
    tools.register(blocking);

    // Five children block at once: the sub-agent cap has to admit all of them, and the
    // tool pool needs room if a batch were ever routed through it instead of inline.
    let config = AgentConfig {
        max_tool_parallelism: 8,
        max_subagent_parallelism: 8,
        ..AgentConfig::default()
    };
    let model = Arc::new(TestModel::new(|_depth, _turns| calls("blocking")));
    let runtime = new_runtime(config, model, &tools);
    let (_root, context) = root(&runtime, "s1", "main", "root");
    let (_sibling, sibling) = root(&runtime, "s1", "other", "sibling root");
    let (_foreign, foreign) = root(&runtime, "s2", "main", "foreign root");

    let a = dispatched(&runtime, &context, "a", true);
    let b = dispatched(&runtime, &context, "b", true);
    let c = dispatched(&runtime, &sibling, "c", true);
    let d = dispatched(&runtime, &foreign, "d", true);
    let a_context = runtime
        .subagent_context("s1", &a.uid)
        .expect("a running child is a registered parent");
    let grandchild = dispatched(&runtime, &a_context, "grandchild", true);
    for _ in 0..5 {
        observed
            .recv_timeout(WAIT)
            .expect("a blocking tool started");
    }
    assert_eq!(grandchild.parent_uid, a.uid);

    // Cancelling one child takes its descendants with it and leaves the sibling branch
    // alone.
    let single = runtime
        .control_subagents("s1", "main", cancel_request(&a.uid))
        .expect("a cancel is a valid control call");
    assert!(single[0].error.is_none(), "{single:?}");
    assert_eq!(
        query_one(&runtime, "s1", "main", &a.uid).status,
        SubAgentStatus::Canceled
    );
    assert_eq!(
        query_one(&runtime, "s1", &a.uid, &grandchild.uid).status,
        SubAgentStatus::Canceled,
        "cancellation is recursive on the child's lineage"
    );
    assert_eq!(
        query_one(&runtime, "s1", "main", &b.uid).status,
        SubAgentStatus::InPending,
        "a sibling of the canceled child keeps running"
    );
    assert_eq!(
        query_one(&runtime, "s1", "other", &c.uid).status,
        SubAgentStatus::InPending,
        "another parent's child is untouched"
    );

    // A batch cancel reaches the caller's direct children only.
    let batch = runtime
        .control_subagents("s1", "main", control_request(ControlAction::Cancel))
        .expect("a batch cancel is a valid call");
    let mut canceled: Vec<&str> = batch.iter().map(|result| result.uid.as_str()).collect();
    canceled.sort();
    let mut expected = vec![a.uid.as_str(), b.uid.as_str()];
    expected.sort();
    assert_eq!(
        canceled, expected,
        "a batch cancel is scoped to direct children of the caller"
    );
    assert!(batch.iter().all(|result| result.error.is_none()));
    assert!(batch
        .iter()
        .all(|result| result.status == SubAgentStatus::Canceled));

    // The same agent name in another session cannot see or control these children.
    assert!(runtime.query_subagents("s2", "main", Some(&b.uid)).is_err());
    assert!(
        runtime
            .query_subagents("s2", "main", None)
            .expect("listing succeeds")
            .iter()
            .all(|snapshot| snapshot.uid != b.uid && snapshot.uid != a.uid),
        "query is session scoped"
    );
    let foreign_control = runtime.control_subagents("s2", "main", cancel_request(&b.uid));
    assert!(
        foreign_control.is_err(),
        "control is session scoped: {foreign_control:?}"
    );
    assert_eq!(
        query_one(&runtime, "s1", "other", &c.uid).status,
        SubAgentStatus::InPending
    );

    // Shutdown stops admission and cancels the whole managed tree.
    runtime.cancel_all_subagents();
    for (session, parent, uid) in [
        ("s1", "other", c.uid.as_str()),
        ("s2", "main", d.uid.as_str()),
    ] {
        assert_eq!(
            query_one(&runtime, session, parent, uid).status,
            SubAgentStatus::Canceled,
            "shutdown cancels every managed conversation"
        );
    }
    let (lock, signal) = &*gate;
    *lock.lock().expect("blocking gate poisoned") = true;
    signal.notify_all();
}

#[test]
fn child_tools_run_inline_so_an_approval_wait_cannot_starve_the_pool() {
    let tools = ToolRegistry::new();
    let (gated, gated_runs) = CountingTool::gated("gated");
    let (probe, probe_runs) = CountingTool::plain("probe");
    tools.register(gated);
    tools.register(probe);

    // One tool worker: any child batch that clings to it would starve the parent.
    let config = AgentConfig {
        max_tool_parallelism: 1,
        ..AgentConfig::default()
    };
    let model = Arc::new(TestModel::new(|depth, turns| match (depth, turns) {
        (1, 0) => calls("gated"),
        (1, _) => says("child finished"),
        _ => says("root answer"),
    }));
    let runtime = new_runtime(config, model, &tools);
    let (_root, context) = root(&runtime, "session", "main", "root");
    // A second root shares the runtime's tool pool but not the parent's mailbox, so its
    // own tool call is never refused by the pending approval interrupt.
    let (_observer, observer) = root(&runtime, "session", "observer", "observer root");

    let child = dispatched(&runtime, &context, "wait for the parent", false);
    let requests = pending_requests(&child);
    assert_eq!(requests.len(), 1);
    let approval_id = requests[0].id.clone();

    // Another agent issues its own tool call while the child waits on the decision.
    let (reply, observed) = mpsc::channel();
    let probe_context = observer.clone();
    std::thread::spawn(move || {
        let results = ToolLoop::execute_batch(&probe_context, &[tool_call("probe-1", "probe")]);
        let content = results
            .first()
            .map(|result| result.content.clone())
            .unwrap_or_default();
        let _ = reply.send(content);
    });

    let first = observed.recv_timeout(Duration::from_millis(750));
    if first.is_err() {
        // Release the child before failing so the pool cannot stay occupied afterwards.
        let _ = runtime.control_subagents(
            "session",
            "main",
            approval_decision(&child.uid, &approval_id, ApprovalDecision::Deny),
        );
        let _ = observed.recv_timeout(WAIT);
        runtime.cancel_all_subagents();
        panic!("a managed child blocked on approval held the runtime's only tool worker");
    }
    let content = first.expect("probe result");
    assert!(
        content.contains("probe ran"),
        "the parent's own tool call completed: {content}"
    );
    assert_eq!(probe_runs.load(Ordering::Acquire), 1);

    // Leave nothing behind: denying ends the child's wait cooperatively.
    let denied = runtime
        .control_subagents(
            "session",
            "main",
            approval_decision(&child.uid, &approval_id, ApprovalDecision::Deny),
        )
        .expect("a deny is a valid decision");
    assert!(denied[0].error.is_none(), "{denied:?}");
    await_completed(&runtime, "session", "main", &child.uid);
    assert_eq!(
        gated_runs.load(Ordering::Acquire),
        0,
        "the denied tool still never ran"
    );
}

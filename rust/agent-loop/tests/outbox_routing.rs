//! End-to-end admission checks: the tool path and the sub-agent lane.

use lll_agent_loop::model::{
    FunctionCall, Message, ModelClient, ModelFailure, ModelFailureKind, Reply, ToolCall,
};
use lll_agent_loop::outbox::{Outbox, OutboxLane, OutboxPolicy, OutboxRequest};
use lll_agent_loop::tool::{Tool, ToolContext, ToolResult, ToolSchema};
use lll_agent_loop::tool_loop::ToolLoop;
use lll_agent_loop::{
    AgentConfig, AgentRuntime, CancellationToken, TaskKind, TaskMode, TaskSpec, TaskState,
    ToolRegistry,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(5);

fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        if ready() {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("condition was not met before the deadline");
}

/// The outbox tests never call the model.
struct NoModel;

impl ModelClient for NoModel {
    fn complete(&self, _: &[Message], _: &[Value], _: &AgentConfig) -> Result<Reply, ModelFailure> {
        Err(ModelFailure::new(
            ModelFailureKind::Fatal,
            "the outbox test never calls the model",
        ))
    }
}

fn runtime(config: AgentConfig, tools: ToolRegistry) -> Arc<AgentRuntime> {
    Arc::new(AgentRuntime::new(config, Arc::new(NoModel), tools))
}

fn context(runtime: &AgentRuntime, agent: &str) -> ToolContext {
    ToolContext {
        session_id: "session".into(),
        agent_id: agent.into(),
        depth: 0,
        foreground: true,
        config: runtime.config().clone(),
        tasks: runtime.tasks().clone(),
        inbox: runtime.inbox().clone(),
        runtime: runtime.clone(),
        cancellation: CancellationToken::default(),
    }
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

/// Counts executions so a test can prove a call did not start.
struct ProbeTool {
    name: &'static str,
    policy: OutboxPolicy,
    executions: Arc<AtomicUsize>,
}

impl ProbeTool {
    fn new(name: &'static str, policy: OutboxPolicy) -> (Self, Arc<AtomicUsize>) {
        let executions = Arc::new(AtomicUsize::new(0));
        (
            Self {
                name,
                policy,
                executions: executions.clone(),
            },
            executions,
        )
    }
}

impl Tool for ProbeTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.name.into(),
            description: "probe".into(),
            parameters: json!({"type": "object"}),
        }
    }

    fn outbox_policy(&self) -> OutboxPolicy {
        self.policy
    }

    fn execute(&self, _: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        self.executions.fetch_add(1, Ordering::AcqRel);
        Ok(ToolResult::ok(call, "ran"))
    }
}

/// A permit holder plus the gate it waits on. Mirrors a tool body or a sub-agent run.
struct Held {
    thread: thread::JoinHandle<()>,
}

fn hold_permit(
    outbox: &Outbox,
    request: OutboxRequest,
) -> (Held, mpsc::Sender<()>, mpsc::Receiver<()>) {
    let outbox = outbox.clone();
    let (started_tx, started_rx) = mpsc::channel();
    let (gate_tx, gate_rx) = mpsc::channel();
    let thread = thread::spawn(move || {
        let permit = outbox
            .submit(request, &CancellationToken::default())
            .expect("an idle lane must admit");
        let _ = started_tx.send(());
        let _ = gate_rx.recv_timeout(Duration::from_secs(10));
        drop(permit);
    });
    (Held { thread }, gate_tx, started_rx)
}

#[test]
fn an_approved_call_waits_in_the_outbox_before_its_body_runs() {
    let (probe, executions) = ProbeTool::new("probe", OutboxPolicy::Queue);
    let tools = ToolRegistry::new();
    tools.register(probe);
    let runtime = runtime(
        AgentConfig {
            max_tool_parallelism: 1,
            tool_timeout_millis: 0,
            ..AgentConfig::default()
        },
        tools,
    );
    assert_eq!(runtime.outbox().available(OutboxLane::Tool), 1);

    // Another agent owns the only permit, so the approved call must queue.
    let (held, gate, started) = hold_permit(
        runtime.outbox(),
        OutboxRequest::tool("other").with_owner("session", "other"),
    );
    started
        .recv_timeout(WAIT)
        .expect("the permit holder started");

    let batch = {
        let runtime = runtime.clone();
        let context = context(&runtime, "main");
        thread::spawn(move || ToolLoop::execute_batch(&context, &[call("a", "probe")]))
    };
    wait_until(|| runtime.outbox_snapshot().tool_queued == 1);
    let snapshot = runtime.outbox_snapshot();
    assert_eq!(snapshot.tool_running, 1);
    assert_eq!(snapshot.tool_limit, 1);
    assert_eq!(snapshot.queue[0].name, "probe");
    assert_eq!(snapshot.queue[0].agent_id, "main");
    assert_eq!(
        executions.load(Ordering::Acquire),
        0,
        "an approved call must not run before the outbox admits it"
    );

    gate.send(()).expect("release the permit");
    let results = batch.join().expect("tool batch");
    held.thread.join().expect("permit holder");
    assert_eq!(results.len(), 1);
    assert!(!results[0].error, "{:?}", results[0]);
    assert_eq!(executions.load(Ordering::Acquire), 1);
    assert_eq!(runtime.outbox_snapshot().stats.admitted, 2);
}

#[test]
fn a_privileged_tool_bypasses_a_saturated_lane() {
    let (kill, kill_runs) = ProbeTool::new("kill", OutboxPolicy::Bypass);
    let tools = ToolRegistry::new();
    tools.register(kill);
    let runtime = runtime(
        AgentConfig {
            max_tool_parallelism: 1,
            tool_timeout_millis: 0,
            ..AgentConfig::default()
        },
        tools,
    );

    let (held, gate, started) = hold_permit(
        runtime.outbox(),
        OutboxRequest::tool("held").with_owner("session", "other"),
    );
    started
        .recv_timeout(WAIT)
        .expect("the permit holder started");

    let context = context(&runtime, "main");
    let result = ToolLoop::execute_one(&context, &call("k", "kill"));
    assert!(!result.error, "{:?}", result);
    assert_eq!(kill_runs.load(Ordering::Acquire), 1);
    let snapshot = runtime.outbox_snapshot();
    assert_eq!(snapshot.stats.bypassed, 1);
    assert_eq!(
        snapshot.tool_running, 1,
        "a bypass must not consume lane capacity"
    );

    gate.send(()).expect("release the permit");
    held.thread.join().expect("permit holder");
}

#[test]
fn a_second_subagent_queues_instead_of_failing() {
    let runtime = runtime(
        AgentConfig {
            max_subagent_parallelism: 1,
            background_worker_threads: 1,
            ..AgentConfig::default()
        },
        ToolRegistry::new(),
    );

    let (gate, gate_rx) = mpsc::channel::<()>();
    let gate_rx = Arc::new(Mutex::new(gate_rx));
    let first = {
        let gate = gate_rx.clone();
        runtime
            .dispatch_task(
                "session",
                "main",
                TaskSpec::new(TaskKind::SubAgent, TaskMode::Poll, "first"),
                move |_| {
                    let _ = gate
                        .lock()
                        .expect("gate")
                        .recv_timeout(Duration::from_secs(10));
                    Ok("first finished".into())
                },
            )
            .expect("the first round is admitted")
    };
    wait_until(|| {
        runtime
            .tasks()
            .get(&first.uid)
            .is_some_and(|task| task.state == TaskState::Running)
    });

    // The lane is saturated: dispatch still succeeds and the round waits its turn.
    let second = runtime
        .dispatch_task(
            "session",
            "main",
            TaskSpec::new(TaskKind::SubAgent, TaskMode::Poll, "second"),
            |_| Ok("second finished".into()),
        )
        .expect("a saturated lane must queue, not reject");
    assert_eq!(
        runtime.tasks().get(&second.uid).map(|task| task.state),
        Some(TaskState::Queued)
    );
    wait_until(|| runtime.outbox_snapshot().subagent_queued == 1);
    let snapshot = runtime.outbox_snapshot();
    assert_eq!(snapshot.subagent_running, 1);
    assert_eq!(snapshot.subagent_queued, 1);
    assert_eq!(snapshot.queue[0].lane, "subagent");

    gate.send(()).expect("release the first round");
    wait_until(|| {
        runtime
            .tasks()
            .get(&second.uid)
            .is_some_and(|task| task.state == TaskState::Completed)
    });
    assert_eq!(
        runtime.tasks().get(&first.uid).map(|task| task.state),
        Some(TaskState::Completed)
    );
    wait_until(|| runtime.active_subagent_count() == 0);
    assert_eq!(runtime.outbox_snapshot().subagent_queued, 0);
}

#[test]
fn per_tool_limits_come_from_the_agent_config() {
    let mut per_tool = BTreeMap::new();
    per_tool.insert("gated".to_string(), 1usize);
    let runtime = runtime(
        AgentConfig {
            max_tool_parallelism: 4,
            tool_parallel_limits: per_tool,
            ..AgentConfig::default()
        },
        ToolRegistry::new(),
    );
    let outbox = runtime.outbox();
    let held = outbox
        .submit(OutboxRequest::tool("gated"), &CancellationToken::default())
        .expect("an idle lane must admit");
    assert!(
        !outbox.admits(&OutboxRequest::tool("gated")),
        "the configured per-tool cap must reach the outbox"
    );
    assert!(
        outbox.admits(&OutboxRequest::tool("other")),
        "a different tool is bounded only by the lane"
    );
    drop(held);
    assert!(outbox.admits(&OutboxRequest::tool("gated")));
}

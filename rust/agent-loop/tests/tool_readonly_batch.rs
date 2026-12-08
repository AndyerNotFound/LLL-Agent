use lll_agent_loop::model::{
    FunctionCall, Message, ModelClient, ModelFailure, ModelFailureKind, Reply, ToolCall,
};
use lll_agent_loop::tool::{CancellationToken, Tool, ToolContext, ToolResult, ToolSchema};
use lll_agent_loop::tool_loop::ToolLoop;
use lll_agent_loop::{AgentConfig, AgentRuntime, ToolRegistry};
use serde_json::{json, Value};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const PHASE_WAIT: Duration = Duration::from_secs(5);
const TOOL_GATE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy)]
enum Phase {
    InitialReads,
    Write,
    FinalReads,
}

impl Phase {
    fn index(self) -> usize {
        match self {
            Self::InitialReads => 0,
            Self::Write => 1,
            Self::FinalReads => 2,
        }
    }
}

#[derive(Default)]
struct ProbeSnapshot {
    active: [usize; 3],
    maximum_active: [usize; 3],
    active_total: usize,
    maximum_active_total: usize,
    released: [bool; 3],
    write_started_alone: bool,
    write_finished: bool,
    final_reads_started_after_write: bool,
}

#[derive(Default)]
struct ProbeState {
    snapshot: Mutex<ProbeSnapshot>,
    changed: Condvar,
}

impl ProbeState {
    fn start(&self, phase: Phase) {
        let mut snapshot = self.snapshot.lock().expect("probe state poisoned");
        let phase_index = phase.index();
        if matches!(phase, Phase::Write) {
            snapshot.write_started_alone = snapshot.active[Phase::InitialReads.index()] == 0
                && snapshot.active[Phase::FinalReads.index()] == 0;
        }
        if matches!(phase, Phase::FinalReads) {
            snapshot.final_reads_started_after_write = snapshot.write_finished;
        }
        snapshot.active[phase_index] += 1;
        snapshot.active_total += 1;
        snapshot.maximum_active[phase_index] =
            snapshot.maximum_active[phase_index].max(snapshot.active[phase_index]);
        snapshot.maximum_active_total = snapshot.maximum_active_total.max(snapshot.active_total);
        self.changed.notify_all();
    }

    fn finish(&self, phase: Phase) {
        let mut snapshot = self.snapshot.lock().expect("probe state poisoned");
        snapshot.active[phase.index()] -= 1;
        snapshot.active_total -= 1;
        if matches!(phase, Phase::Write) {
            snapshot.write_finished = true;
        }
        self.changed.notify_all();
    }

    fn wait_for_active(&self, phase: Phase, expected: usize, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut snapshot = self.snapshot.lock().expect("probe state poisoned");
        while snapshot.active[phase.index()] < expected {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (next, result) = self
                .changed
                .wait_timeout(snapshot, remaining)
                .expect("probe state poisoned");
            snapshot = next;
            if result.timed_out() && snapshot.active[phase.index()] < expected {
                return false;
            }
        }
        true
    }

    fn wait_for_total_active(&self, expected: usize, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut snapshot = self.snapshot.lock().expect("probe state poisoned");
        while snapshot.active_total < expected {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (next, result) = self
                .changed
                .wait_timeout(snapshot, remaining)
                .expect("probe state poisoned");
            snapshot = next;
            if result.timed_out() && snapshot.active_total < expected {
                return false;
            }
        }
        true
    }

    fn active(&self, phase: Phase) -> usize {
        self.snapshot.lock().expect("probe state poisoned").active[phase.index()]
    }

    fn release(&self, phase: Phase) {
        let mut snapshot = self.snapshot.lock().expect("probe state poisoned");
        snapshot.released[phase.index()] = true;
        self.changed.notify_all();
    }

    fn release_all(&self) {
        let mut snapshot = self.snapshot.lock().expect("probe state poisoned");
        snapshot.released = [true; 3];
        self.changed.notify_all();
    }

    fn wait_for_release(&self, phase: Phase) {
        let deadline = Instant::now() + TOOL_GATE_TIMEOUT;
        let mut snapshot = self.snapshot.lock().expect("probe state poisoned");
        while !snapshot.released[phase.index()] {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return;
            }
            let (next, result) = self
                .changed
                .wait_timeout(snapshot, remaining)
                .expect("probe state poisoned");
            snapshot = next;
            if result.timed_out() && !snapshot.released[phase.index()] {
                return;
            }
        }
    }
}

struct BatchProbe {
    name: &'static str,
    read_only: bool,
    state: Arc<ProbeState>,
}

impl Tool for BatchProbe {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.name.into(),
            description: "records batch execution boundaries".into(),
            parameters: json!({"type": "object", "properties": {}}),
        }
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn execute(&self, _: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        let phase = match call.id.as_str() {
            "r1" | "r2" | "r3" => Phase::InitialReads,
            "w" => Phase::Write,
            "r4" | "r5" => Phase::FinalReads,
            other => return Err(format!("unexpected call id `{other}`")),
        };
        self.state.start(phase);
        self.state.wait_for_release(phase);
        self.state.finish(phase);
        Ok(ToolResult::ok(call, "ran"))
    }
}

struct NoModel;

impl ModelClient for NoModel {
    fn complete(&self, _: &[Message], _: &[Value], _: &AgentConfig) -> Result<Reply, ModelFailure> {
        Err(ModelFailure::new(
            ModelFailureKind::Fatal,
            "the read-only batch test never calls the model",
        ))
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

fn context(runtime: &AgentRuntime) -> ToolContext {
    ToolContext {
        session_id: "session".into(),
        agent_id: "root".into(),
        depth: 0,
        foreground: true,
        config: runtime.config().clone(),
        tasks: runtime.tasks().clone(),
        inbox: runtime.inbox().clone(),
        runtime: runtime.clone(),
        cancellation: CancellationToken::default(),
    }
}

fn tools(state: &Arc<ProbeState>) -> ToolRegistry {
    let tools = ToolRegistry::new();
    tools.register(BatchProbe {
        name: "read",
        read_only: true,
        state: state.clone(),
    });
    tools.register(BatchProbe {
        name: "write",
        read_only: false,
        state: state.clone(),
    });
    tools
}

fn calls() -> Vec<ToolCall> {
    vec![
        call("r1", "read"),
        call("r2", "read"),
        call("r3", "read"),
        call("w", "write"),
        call("r4", "read"),
        call("r5", "read"),
    ]
}

fn run_batch(
    runtime: AgentRuntime,
    calls: Vec<ToolCall>,
) -> (thread::JoinHandle<()>, mpsc::Receiver<Vec<ToolResult>>) {
    let context = context(&runtime);
    let (results_tx, results_rx) = mpsc::channel();
    let batch = thread::spawn(move || {
        let _ = results_tx.send(ToolLoop::execute_batch(&context, &calls));
    });
    (batch, results_rx)
}

#[test]
fn read_only_runs_overlap_and_writes_fence_adjacent_read_groups() {
    let state = Arc::new(ProbeState::default());
    let runtime = AgentRuntime::new(
        AgentConfig {
            max_tool_parallelism: 6,
            respect_read_only: true,
            tool_timeout_millis: 0,
            ..AgentConfig::default()
        },
        Arc::new(NoModel),
        tools(&state),
    );
    let (batch, results_rx) = run_batch(runtime, calls());

    let initial_reads_overlapped = state.wait_for_active(Phase::InitialReads, 3, PHASE_WAIT);
    state.release(Phase::InitialReads);

    let write_started = state.wait_for_active(Phase::Write, 1, PHASE_WAIT);
    let write_ran_alone = write_started
        && state.active(Phase::InitialReads) == 0
        && state.active(Phase::FinalReads) == 0;
    state.release(Phase::Write);

    let final_reads_overlapped = state.wait_for_active(Phase::FinalReads, 2, PHASE_WAIT);
    let final_reads_followed_write = final_reads_overlapped && state.active(Phase::Write) == 0;
    state.release_all();

    let results = results_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the batch returns after every test gate is released");
    batch.join().expect("the batch worker did not panic");

    assert!(
        initial_reads_overlapped,
        "the first three reads must overlap"
    );
    assert!(
        write_ran_alone,
        "the write must start after the first reads finish"
    );
    assert!(final_reads_overlapped, "the last two reads must overlap");
    assert!(
        final_reads_followed_write,
        "the last reads must start after the write finishes"
    );
    assert_eq!(
        results
            .iter()
            .map(|result| result.call_id.as_str())
            .collect::<Vec<_>>(),
        vec!["r1", "r2", "r3", "w", "r4", "r5"]
    );
    assert!(results.iter().all(|result| !result.error));

    let snapshot = state.snapshot.lock().expect("probe state poisoned");
    assert_eq!(snapshot.maximum_active[Phase::InitialReads.index()], 3);
    assert_eq!(snapshot.maximum_active[Phase::FinalReads.index()], 2);
    assert_eq!(snapshot.maximum_active_total, 3);
    assert!(snapshot.write_started_alone);
    assert!(snapshot.write_finished);
    assert!(snapshot.final_reads_started_after_write);
}

#[test]
fn read_only_scheduling_stays_off_by_default() {
    assert!(!AgentConfig::default().respect_read_only);
    let state = Arc::new(ProbeState::default());
    let runtime = AgentRuntime::new(
        AgentConfig {
            max_tool_parallelism: 6,
            tool_timeout_millis: 0,
            ..AgentConfig::default()
        },
        Arc::new(NoModel),
        tools(&state),
    );
    let (batch, results_rx) = run_batch(runtime, calls());

    let full_batch_overlapped = state.wait_for_total_active(6, PHASE_WAIT);
    state.release_all();
    let results = results_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the batch returns after every test gate is released");
    batch.join().expect("the batch worker did not panic");

    assert!(
        full_batch_overlapped,
        "the default scheduler submits the whole batch"
    );
    assert_eq!(
        state
            .snapshot
            .lock()
            .expect("probe state poisoned")
            .maximum_active_total,
        6
    );
    assert_eq!(results.len(), 6);
    assert!(results.iter().all(|result| !result.error));
}

//! One bridge session: open, serve turns, stop.
//!
//! The session owns the runtime and the loop. Everything the host needs to
//! decide is in the `open` frame; everything the loop needs to decide is in the
//! crate. No state is inferred from the environment.
//!
//! # Threads, and who reads what
//!
//! The control queue has exactly **one** consumer: the control thread. It must,
//! because the loop borrows itself mutably for the whole turn and cannot poll
//! for frames while it runs. Splitting the queue between two readers would let
//! each steal the other's frame.
//!
//! * the control thread reads control frames. `abort` and `shutdown` it acts on
//!   itself, because that is the whole point of it running during a turn. A
//!   `run` frame it hands to the session through a small queue.
//! * the session thread drains that queue between turns and runs the loop.
//!
//! The live turn's cancellation token is shared through a mutex, so an `abort`
//! meant for turn *n* can never cancel turn *n+1*.

use super::approval::HostApprovalHandler;
use super::channel::{Channel, DEFAULT_REQUEST_TIMEOUT};
use super::model::HostModelClient;
use super::protocol::{
    BridgeFrame, HostFrame, LoopLimits, OpenRequest, ReadyNotice, TurnEnd, WorkspaceRequest,
    PROTOCOL_VERSION,
};
use super::tool::{builtin_workspace_tool_names, register_host_tools};
use crate::agent_loop::{AgentRuntime, RunStatus};
use crate::config::AgentConfig;
use crate::model::ModelClient;
use crate::tool::{CancellationToken, ToolRegistry};
use crate::workspace::{MaskStyle, Workspace, WorkspaceConfig};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// How long the control thread blocks before re-checking its stop flag.
const CONTROL_POLL: Duration = Duration::from_millis(100);

/// How long the host has to send the opening frame.
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);

/// Why a session stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum SessionEnd {
    /// The host asked to stop.
    Shutdown,
    /// The host closed the bridge.
    Closed,
    /// A frame could not be honoured before any turn ran.
    Rejected(String),
}

/// Serve one bridge session on an already connected channel.
///
/// The opening frame is read here, before the control thread exists, so a
/// rejected session never starts a thread that would have to be stopped.
pub fn serve(channel: Arc<Channel>) -> SessionEnd {
    let open = match read_open(&channel) {
        Ok(open) => open,
        Err(error) => {
            channel.report("protocol", error.clone(), true);
            return SessionEnd::Rejected(error);
        }
    };
    if open.protocol != PROTOCOL_VERSION {
        let detail = format!(
            "the host speaks bridge protocol {} but this build speaks {PROTOCOL_VERSION}",
            open.protocol
        );
        channel.report("unsupported", detail.clone(), true);
        return SessionEnd::Rejected(detail);
    }
    let session = match Session::build(&channel, open) {
        Ok(session) => session,
        Err(detail) => {
            channel.report("unsupported", detail.clone(), true);
            return SessionEnd::Rejected(detail);
        }
    };
    if channel
        .send(&BridgeFrame::Ready(session.ready.clone()))
        .is_err()
    {
        return SessionEnd::Closed;
    }
    session.run(channel)
}

/// Wait for the first frame and require it to be `open`.
fn read_open(channel: &Channel) -> Result<OpenRequest, String> {
    let Some(frame) = channel.next_control(OPEN_TIMEOUT) else {
        return if channel.is_closed() {
            Err("the host closed the bridge before opening a session".into())
        } else {
            Err("the host did not open a session in time".into())
        };
    };
    match frame {
        HostFrame::Open(open) => Ok(*open),
        other => Err(format!(
            "the first frame must be `open`, not `{}`",
            frame_name(&other)
        )),
    }
}

fn frame_name(frame: &HostFrame) -> &'static str {
    match frame {
        HostFrame::Open(_) => "open",
        HostFrame::Run { .. } => "run",
        HostFrame::Abort => "abort",
        HostFrame::Shutdown => "shutdown",
        HostFrame::Dispatch { .. } => "dispatch",
        HostFrame::Query { .. } => "query",
        HostFrame::Control { .. } => "control",
    }
}

/// The token of the turn currently running, shared with the control thread.
struct LiveToken(Mutex<CancellationToken>);

impl LiveToken {
    fn current(&self) -> CancellationToken {
        self.0.lock().expect("live token poisoned").clone()
    }

    /// Replace the token so a cancel meant for the finished turn cannot reach
    /// the next one.
    fn replace(&self, token: CancellationToken) {
        *self.0.lock().expect("live token poisoned") = token;
    }

    fn cancel(&self) {
        self.0.lock().expect("live token poisoned").cancel();
    }
}

/// Turn requests handed from the control thread to the session.
#[derive(Default)]
struct RunQueue {
    pending: Mutex<VecDeque<String>>,
    signal: Condvar,
    closed: AtomicBool,
}

impl RunQueue {
    fn push(&self, input: String) {
        self.pending
            .lock()
            .expect("run queue poisoned")
            .push_back(input);
        self.signal.notify_all();
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.signal.notify_all();
    }

    /// Block for the next turn. `None` means the session should stop.
    fn next(&self) -> Option<String> {
        let mut pending = self.pending.lock().expect("run queue poisoned");
        loop {
            if let Some(input) = pending.pop_front() {
                return Some(input);
            }
            if self.closed.load(Ordering::Acquire) {
                return None;
            }
            pending = self.signal.wait(pending).expect("run queue poisoned");
        }
    }
}

/// A built, ready-to-serve session.
struct Session {
    runtime: AgentRuntime,
    session_id: String,
    agent_id: String,
    system_prompt: String,
    ready: ReadyNotice,
    token: Arc<LiveToken>,
    runs: Arc<RunQueue>,
    /// Set by the control thread when the host wants the process to stop.
    shutdown: Arc<AtomicBool>,
    turn_id: u64,
    enable_subagents: bool,
    checkpoint: Option<crate::agent_loop::LoopCheckpoint>,
}

impl Session {
    fn build(channel: &Arc<Channel>, open: OpenRequest) -> Result<Self, String> {
        if open.session_id.trim().is_empty() || open.agent_id.trim().is_empty() {
            return Err("session_id and agent_id must be nonempty".into());
        }
        let conversation = open
            .conversation
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| open.agent_id.clone());

        let registry = ToolRegistry::new();
        // Sub-agent and task-list tools are part of the loop, not the platform:
        // a child runs in this process and asks the host for its model, so the
        // whole hierarchy stays on one side of the bridge.
        if open.limits.enable_subagents.unwrap_or(true)
            && !open.limits.host_subagents_only.unwrap_or(false)
        {
            registry.register(crate::tools::DispatchSubAgentTool);
            registry.register(crate::tools::InspectTool);
            registry.register(crate::tools::ControlSubAgentTool);
        }
        if !open.limits.host_subagents_only.unwrap_or(false) {
            registry.register(crate::tools::UpdateTaskListTool);
        }

        let mut workspace_tools = Vec::new();
        if let Some(request) = &open.workspace {
            let workspace = Workspace::open(workspace_config(request)?, request.strict)
                .map_err(|error| format!("could not open the workspace: {error}"))?;
            crate::tools::register_workspace(Arc::clone(&workspace), &registry);
            workspace_tools = builtin_workspace_tool_names()
                .iter()
                .copied()
                .filter(|name| registry.get(name).is_some())
                .map(str::to_owned)
                .collect();
            workspace_tools.sort();
        }

        if let Some(name) = open
            .tools
            .iter()
            .map(|spec| spec.name.as_str())
            .find(|name| registry.get(name).is_some())
        {
            return Err(format!("host tool `{name}` would replace a built-in tool"));
        }

        let timeout = open
            .limits
            .tool_timeout_millis
            .map(Duration::from_millis)
            .unwrap_or(DEFAULT_REQUEST_TIMEOUT);
        register_host_tools(&open.tools, Arc::clone(channel), timeout, &registry)?;

        let config = agent_config(&open.limits);
        let model: Arc<dyn ModelClient> = Arc::new(HostModelClient::new(
            Arc::clone(channel),
            config.model.clone(),
        ));
        // Approval is the host's call: the person holding the phone decides, and
        // an unreachable host denies rather than approves.
        let approval: Arc<dyn crate::tool::ApprovalHandler> =
            Arc::new(HostApprovalHandler::new(Arc::clone(channel)));
        let runtime = AgentRuntime::with_components_and_task_lists(
            config,
            model,
            registry,
            crate::task::TaskStore::new(),
            crate::inbox::Inbox::new(),
            approval,
            crate::task_list::TaskListStore::memory(),
        );
        runtime
            .register_conversation(&open.session_id, &open.agent_id, &conversation)
            .map_err(|error| format!("could not register the conversation: {error}"))?;

        let tools = runtime
            .agent_tools(&open.session_id, &open.agent_id)
            .names();

        Ok(Self {
            runtime,
            session_id: open.session_id.clone(),
            agent_id: open.agent_id.clone(),
            system_prompt: open.system_prompt,
            ready: ReadyNotice {
                protocol: PROTOCOL_VERSION,
                session_id: open.session_id,
                agent_id: open.agent_id,
                tools,
                workspace_tools,
            },
            token: Arc::new(LiveToken(Mutex::new(CancellationToken::default()))),
            runs: Arc::new(RunQueue::default()),
            shutdown: Arc::new(AtomicBool::new(false)),
            turn_id: 0,
            enable_subagents: open.limits.enable_subagents.unwrap_or(true),
            checkpoint: None,
        })
    }

    /// Serve turns until the host stops or the bridge closes.
    fn run(mut self, channel: Arc<Channel>) -> SessionEnd {
        let control = ControlThread::start(
            Arc::clone(&channel),
            Arc::clone(&self.token),
            Arc::clone(&self.runs),
            Arc::clone(&self.shutdown),
            super::subagents::HostSubAgents::new(
                self.runtime.clone(),
                self.session_id.clone(),
                self.agent_id.clone(),
                self.enable_subagents,
            ),
        );
        let end = loop {
            if self.shutdown.load(Ordering::Acquire) {
                break SessionEnd::Shutdown;
            }
            if channel.is_closed() {
                break SessionEnd::Closed;
            }
            let Some(input) = self.runs.next() else {
                break if channel.is_closed() {
                    SessionEnd::Closed
                } else {
                    SessionEnd::Shutdown
                };
            };
            self.turn_id += 1;
            let turn = self.turn_id;
            // A fresh token per turn: the control thread reads it through the
            // mutex, so an abort during this turn reaches this turn only.
            self.token.replace(CancellationToken::default());
            let outcome = self.run_turn(turn, &input);
            if channel.send(&BridgeFrame::TurnEnd(outcome)).is_err() {
                break SessionEnd::Closed;
            }
        };
        control.stop();
        end
    }

    fn run_turn(&mut self, turn: u64, input: &str) -> TurnEnd {
        let mut agent = self.runtime.new_loop_with_cancellation(
            &self.session_id,
            &self.agent_id,
            0,
            true,
            self.token.current(),
        );
        if let Some(checkpoint) = self.checkpoint.take() {
            agent.restore_checkpoint(checkpoint);
        } else if !self.system_prompt.is_empty() {
            agent.set_system_prompt(self.system_prompt.clone());
        }
        // The sink stays empty on purpose: the host produced the text it is
        // streaming, so echoing it back would make every character arrive twice.
        // A sink is still needed to make the loop take the streaming path, which
        // is what lets the host paint before the reply is complete.
        let result =
            agent.run_with_events((!input.is_empty()).then_some(input), &mut |_event| Ok(()));
        self.checkpoint = Some(agent.checkpoint());
        TurnEnd {
            turn_id: turn,
            status: status_name(result.status).to_owned(),
            output: result.output,
            error: result.error,
            steps: result.steps,
            usage: result.usage,
        }
    }
}

fn status_name(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Completed => "completed",
        RunStatus::MaxSteps => "max_steps",
        RunStatus::Aborted => "aborted",
        RunStatus::Error => "error",
    }
}

fn agent_config(limits: &LoopLimits) -> AgentConfig {
    let mut config = AgentConfig::default();
    if let Some(steps) = limits.max_steps {
        config.max_steps = steps.max(1);
    }
    if let Some(parallelism) = limits.max_tool_parallelism {
        config.max_tool_parallelism = parallelism.max(1);
    }
    config.respect_read_only = limits.respect_read_only.unwrap_or(false);
    if let Some(millis) = limits.tool_timeout_millis {
        config.tool_timeout_millis = millis;
    }
    if let Some(tokens) = limits.context_token_limit {
        config.context_token_limit = tokens;
    }
    // A host-driven agent is never itself a sub-agent: depth, model selection
    // and child approval routing belong to the runtime, not the host config.
    config.subagent_model_selection = true;
    config.subagent_tool_approval = limits.subagent_tool_approval.unwrap_or(true);
    if let Some(depth) = limits.max_agent_depth {
        config.max_agent_depth = depth.max(1);
    }
    if let Some(parallelism) = limits.max_subagent_parallelism {
        config.max_subagent_parallelism = parallelism.max(1);
    }
    config
}

fn workspace_config(request: &WorkspaceRequest) -> Result<WorkspaceConfig, String> {
    let mask = match request.mask.as_deref() {
        Some("home") => MaskStyle::Home,
        Some("root") | None => MaskStyle::Root,
        Some(other) => return Err(format!("unknown mask style `{other}`")),
    };
    let mut config = WorkspaceConfig {
        root: Some(request.root.clone().into()),
        mask,
        mask_paths: request.mask_paths,
        strict: request.strict,
        ..WorkspaceConfig::default()
    };
    if let Some(bytes) = request.max_read_bytes {
        config.max_read_bytes = bytes;
    }
    if let Some(bytes) = request.max_output_bytes {
        config.max_output_bytes = bytes;
    }
    if let Some(millis) = request.max_command_millis {
        config.max_command_millis = millis;
    }
    if let Some(files) = request.max_map_files {
        config.map_max_files = files;
    }
    Ok(config)
}

/// The only consumer of the control queue.
///
/// `abort` and `shutdown` are handled here, because they must work while the
/// loop owns the session. A `run` is forwarded, because starting a turn needs
/// the session's mutable borrow.
struct ControlThread {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl ControlThread {
    fn start(
        channel: Arc<Channel>,
        token: Arc<LiveToken>,
        runs: Arc<RunQueue>,
        shutdown: Arc<AtomicBool>,
        mut subagents: super::subagents::HostSubAgents,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("host-bridge-control".into())
            .spawn(move || {
                while !flag.load(Ordering::Acquire) {
                    if channel.is_closed() {
                        break;
                    }
                    subagents.publish(&channel);
                    match channel.next_control(CONTROL_POLL) {
                        Some(HostFrame::Run { input }) => runs.push(input),
                        Some(HostFrame::Abort) => token.cancel(),
                        Some(HostFrame::Shutdown) => {
                            token.cancel();
                            shutdown.store(true, Ordering::Release);
                            runs.close();
                            break;
                        }
                        // A second `open` cannot replace the live session; the
                        // host is told rather than left thinking it took effect.
                        Some(HostFrame::Open(_)) => channel.report(
                            "protocol",
                            "a session is already open on this bridge",
                            false,
                        ),
                        Some(command) => subagents.command(&channel, command),
                        None => {}
                    }
                }
                // Reaching here means no more turns can start, whatever the
                // reason, so a session blocked on the queue must wake up.
                runs.close();
            })
            .ok();
        Self { stop, handle }
    }

    fn stop(self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_status_has_a_wire_name() {
        assert_eq!(status_name(RunStatus::Completed), "completed");
        assert_eq!(status_name(RunStatus::MaxSteps), "max_steps");
        assert_eq!(status_name(RunStatus::Aborted), "aborted");
        assert_eq!(status_name(RunStatus::Error), "error");
    }

    #[test]
    fn limits_are_applied_and_clamped_to_at_least_one() {
        let config = agent_config(&LoopLimits {
            max_steps: Some(0),
            max_tool_parallelism: Some(0),
            respect_read_only: Some(true),
            tool_timeout_millis: Some(1234),
            context_token_limit: Some(4096),
            ..LoopLimits::default()
        });
        assert_eq!(config.max_steps, 1);
        assert_eq!(config.max_tool_parallelism, 1);
        assert!(config.respect_read_only);
        assert_eq!(config.tool_timeout_millis, 1234);
        assert_eq!(config.context_token_limit, 4096);
    }

    #[test]
    fn absent_limits_keep_the_crate_defaults() {
        let defaults = AgentConfig::default();
        let config = agent_config(&LoopLimits::default());
        assert_eq!(config.max_steps, defaults.max_steps);
        assert_eq!(config.max_tool_parallelism, defaults.max_tool_parallelism);
        assert!(!config.respect_read_only);
        assert_eq!(config.context_token_limit, defaults.context_token_limit);
    }

    #[test]
    fn an_older_limits_payload_defaults_read_only_scheduling_off() {
        let limits: LoopLimits = serde_json::from_value(serde_json::json!({"max_steps": 4}))
            .expect("decode legacy limits");
        assert_eq!(limits.respect_read_only, None);
        assert!(!agent_config(&limits).respect_read_only);
    }

    #[test]
    fn a_limits_payload_can_turn_read_only_scheduling_on() {
        let payload = serde_json::json!({"max_steps": 8, "respect_read_only": true});
        let limits: LoopLimits = serde_json::from_value(payload).expect("decode limits");
        assert_eq!(limits.respect_read_only, Some(true));
        assert_eq!(limits.max_steps, Some(8));
        let config = agent_config(&limits);
        assert!(config.respect_read_only);
        assert_eq!(config.max_steps, 8);
    }

    #[test]
    fn a_workspace_request_maps_its_limits() {
        let config = workspace_config(&WorkspaceRequest {
            root: "/tmp/w".into(),
            mask_paths: true,
            mask: Some("home".into()),
            strict: true,
            max_read_bytes: Some(2048),
            max_output_bytes: Some(4096),
            max_command_millis: Some(5000),
            max_map_files: Some(64),
        })
        .unwrap();
        assert_eq!(config.root.unwrap().to_string_lossy(), "/tmp/w");
        assert!(config.mask_paths);
        assert!(config.strict);
        assert_eq!(config.mask, MaskStyle::Home);
        assert_eq!(config.max_read_bytes, 2048);
        assert_eq!(config.max_output_bytes, 4096);
        assert_eq!(config.max_command_millis, 5000);
        assert_eq!(config.map_max_files, 64);
    }

    #[test]
    fn an_unknown_mask_style_is_refused() {
        let error = workspace_config(&WorkspaceRequest {
            root: "/tmp/w".into(),
            mask_paths: false,
            mask: Some("tilda".into()),
            strict: false,
            max_read_bytes: None,
            max_output_bytes: None,
            max_command_millis: None,
            max_map_files: None,
        })
        .unwrap_err();
        assert!(error.contains("unknown mask style"), "{error}");
    }

    #[test]
    fn a_missing_mask_defaults_to_root() {
        let config = workspace_config(&WorkspaceRequest {
            root: "/tmp/w".into(),
            mask_paths: false,
            mask: None,
            strict: false,
            max_read_bytes: None,
            max_output_bytes: None,
            max_command_millis: None,
            max_map_files: None,
        })
        .unwrap();
        assert_eq!(config.mask, MaskStyle::Root);
    }

    #[test]
    fn replacing_the_token_keeps_a_late_abort_away_from_the_next_turn() {
        let live = LiveToken(Mutex::new(CancellationToken::default()));
        let first = live.current();
        live.cancel();
        assert!(first.is_cancelled());

        live.replace(CancellationToken::default());
        let second = live.current();
        assert!(!second.is_cancelled());
    }

    #[test]
    fn a_run_frame_reaches_the_session_in_order() {
        let queue = RunQueue::default();
        queue.push("first".into());
        queue.push("second".into());
        assert_eq!(queue.next().as_deref(), Some("first"));
        assert_eq!(queue.next().as_deref(), Some("second"));
    }

    #[test]
    fn closing_the_queue_wakes_a_blocked_session() {
        let queue = Arc::new(RunQueue::default());
        let waiting = Arc::clone(&queue);
        let handle = std::thread::spawn(move || waiting.next());
        std::thread::sleep(Duration::from_millis(20));
        queue.close();
        assert_eq!(handle.join().unwrap(), None);
    }

    #[test]
    fn a_pending_run_survives_the_close_so_it_still_runs() {
        let queue = RunQueue::default();
        queue.push("queued".into());
        queue.close();
        assert_eq!(queue.next().as_deref(), Some("queued"));
        assert_eq!(queue.next(), None);
    }
}

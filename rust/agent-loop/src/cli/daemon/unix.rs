use super::{frames, socket, supervisor};
use crate::args::{ClientArgs, ClientOperation, DaemonArgs};
use crate::factory::{self, ROOT, SESSION};
use crate::protocol::{
    self, Request, Response, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES, MAX_TASK_BYTES,
};
use lll_agent_loop::subagent::{ApprovalRequest, ControlResult, SubAgentSnapshot};
use lll_agent_loop::task_list::{TaskAction, TaskListError};
use lll_agent_loop::{AgentRuntime, CancellationToken, OutboxSnapshot};
use serde::Serialize;
use std::collections::HashMap;
use std::io::{self, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const MAX_CLIENTS: usize = 8;
const MAX_DISPATCHES: usize = 4;
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

struct Shared {
    runtime: AgentRuntime,
    root_token: CancellationToken,
    stop: Arc<AtomicBool>,
    root: Arc<supervisor::State>,
    clients: Mutex<HashMap<usize, UnixStream>>,
    dispatches: AtomicUsize,
    max_prompt_bytes: usize,
    root_conversation: String,
}

impl Shared {
    fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        // The exact token owned by GenericAgent, not an unrelated context child.
        // This immediately propagates to its tools and the managed lineage.
        self.root_token.cancel();
    }
}

struct ClientGuard {
    id: usize,
    shared: Arc<Shared>,
}
impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.shared
            .clients
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.id);
    }
}

struct DispatchPermit<'a>(&'a AtomicUsize);
impl Drop for DispatchPermit<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) fn run(mut args: DaemonArgs) -> Result<(), String> {
    if args.source.conversation.is_none() {
        args.source.conversation = Some(crate::factory::CONVERSATION.to_string());
    }
    // Build exactly the same root as one-shot CLI mode, before publishing a socket.
    let ready = factory::build(&args.source)?;
    let uid = socket::effective_uid()?;
    let path = socket::resolve(args.socket, uid)?;
    let (listener, mut lease) = socket::Lease::bind(&path, uid)?;
    let shared = Arc::new(Shared {
        runtime: ready.agent.runtime().clone(),
        root_token: ready.agent.agent().cancellation_token(),
        stop: Arc::new(AtomicBool::new(false)),
        root: Arc::new(supervisor::State::default()),
        clients: Mutex::new(HashMap::new()),
        dispatches: AtomicUsize::new(0),
        max_prompt_bytes: ready.max_prompt_bytes,
        root_conversation: ready.conversation.clone(),
    });
    let root = supervisor::start(ready.agent, shared.stop.clone(), shared.root.clone())?;
    let mut workers = Vec::new();
    let outcome = accept(&listener, &shared, &mut workers);
    shared.request_stop();
    // Stop accepting and unlink only this exact socket before waiting for workers.
    drop(listener);
    lease.cleanup(); // retain the lock throughout the bounded shutdown grace
    for stream in shared
        .clients
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .values()
    {
        let _ = stream.shutdown(Shutdown::Both);
    }
    let runtime = shared.runtime.clone();
    // cancel_all serializes with runtime control. Never let a noncooperative custom
    // admission callback or reroll hold process shutdown hostage on that lock.
    let cancellation = thread::Builder::new()
        .name("lll-daemon-cancel".into())
        .spawn(move || {
            runtime.cancel_all_subagents();
        });
    let cancellation_failed = cancellation.is_err();
    let mut ending = workers;
    ending.push(root);
    if let Ok(thread) = cancellation {
        ending.push(thread);
    }
    let deadline = Instant::now() + SHUTDOWN_GRACE;
    loop {
        reap(&mut ending);
        if ending.is_empty() || Instant::now() >= deadline {
            break;
        }
        thread::sleep(supervisor::POLL);
    }
    // Dropping unfinished handles detaches them; the foreground process then
    // exits. In-process custom work cannot be forcibly unwound safely in Rust.
    drop(ending);
    drop(lease);
    outcome?;
    if cancellation_failed {
        return Err("could not start managed-work cancellation; root token was canceled".into());
    }
    Ok(())
}

fn reap(workers: &mut Vec<JoinHandle<()>>) {
    let mut index = 0;
    while index < workers.len() {
        if workers[index].is_finished() {
            let _ = workers.swap_remove(index).join();
        } else {
            index += 1;
        }
    }
}

fn accept(
    listener: &UnixListener,
    shared: &Arc<Shared>,
    workers: &mut Vec<JoinHandle<()>>,
) -> Result<(), String> {
    let mut next_id = 0usize;
    while !shared.stop.load(Ordering::Acquire) {
        reap(workers);
        match listener.accept() {
            Ok((stream, _)) => {
                let mut clients = shared
                    .clients
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if shared.stop.load(Ordering::Acquire)
                    || workers.len() >= MAX_CLIENTS
                    || clients.len() >= MAX_CLIENTS
                {
                    // No queue, thread, or blocking busy-response write on accept.
                    drop(stream);
                    continue;
                }
                let copy = match stream.try_clone() {
                    Ok(copy) => copy,
                    Err(_) => continue,
                };
                next_id = next_id.wrapping_add(1);
                let id = next_id;
                clients.insert(id, copy);
                drop(clients);
                let guard = ClientGuard {
                    id,
                    shared: shared.clone(),
                };
                match thread::Builder::new()
                    .name("lll-ipc-client".into())
                    .spawn(move || {
                        serve(stream, &guard.shared);
                        drop(guard);
                    }) {
                    Ok(worker) => workers.push(worker),
                    Err(_) => return Err("could not start a bounded client worker".into()),
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(supervisor::POLL)
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err("daemon listener stopped unexpectedly".into()),
        }
    }
    Ok(())
}

fn serve(mut stream: UnixStream, shared: &Shared) {
    let request = frames::read_frame(&mut stream, MAX_REQUEST_BYTES, frames::IO_TIMEOUT)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Request>(&bytes).ok());
    let shutdown = matches!(&request, Some(Request::Shutdown));
    let response = match request {
        Some(request) => execute(shared, request),
        None => Response::failure("invalid, incomplete, timed-out, or oversized request frame"),
    };
    let encoded = protocol::encode(&response, MAX_RESPONSE_BYTES - 1).unwrap_or_else(|_| {
        protocol::encode(
            &Response::failure("response exceeds the size limit"),
            MAX_RESPONSE_BYTES - 1,
        )
        .expect("fixed error envelope fits")
    });
    let _ = frames::write_frame(&mut stream, &encoded);
    if shutdown {
        shared.request_stop();
    }
}

/// Reject oversized serializable results before Response allocates a JSON Value.
fn success(value: impl Serialize) -> Response {
    if protocol::encode(&value, MAX_RESPONSE_BYTES - 256).is_err() {
        return Response::failure("response exceeds the size limit; query a single uid");
    }
    Response::success(value)
}

fn execute(shared: &Shared, request: Request) -> Response {
    if shared.stop.load(Ordering::Acquire) {
        return Response::failure("daemon is stopping");
    }
    match request {
        Request::Dispatch { request } => {
            if let Err(error) = protocol::validate_dispatch(&request, shared.max_prompt_bytes) {
                return Response::failure(error);
            }
            if shared.dispatches.fetch_add(1, Ordering::AcqRel) >= MAX_DISPATCHES {
                shared.dispatches.fetch_sub(1, Ordering::AcqRel);
                return Response::failure("daemon dispatch capacity is busy");
            }
            let _permit = DispatchPermit(&shared.dispatches);
            let Ok(mut context) = shared.runtime.subagent_context(SESSION, ROOT) else {
                return Response::failure("root context is unavailable");
            };
            // Bound the foreground wait even if a future factory permits an
            // unlimited child lifetime. CLI's current child timeout is 300 s.
            context.cancellation = context
                .cancellation
                .with_timeout(frames::FOREGROUND_TIMEOUT);
            match shared.runtime.dispatch_subagent(&context, request) {
                Ok(mut snapshot) => {
                    // Preserve stable agent/execution identities and native
                    // exactly-once delivery for foreground IPC results as well.
                    let _ = shared
                        .runtime
                        .notify_subagent_results(SESSION, ROOT, &snapshot.uid);
                    redact_snapshot(&mut snapshot);
                    success(snapshot)
                }
                Err(_) => Response::failure("sub-agent dispatch failed; diagnostics withheld"),
            }
        }
        Request::Query { uid } => {
            if uid
                .as_ref()
                .is_some_and(|uid| uid.trim().is_empty() || uid.len() > 256)
            {
                return Response::failure("query uid must contain between 1 and 256 bytes");
            }
            match shared
                .runtime
                .query_subagents(SESSION, ROOT, uid.as_deref())
            {
                Ok(mut snapshots) => {
                    for snapshot in &mut snapshots {
                        redact_snapshot(snapshot);
                    }
                    if uid.is_some() {
                        match snapshots.pop() {
                            Some(snapshot) => success(snapshot),
                            None => Response::failure("sub-agent query returned no target"),
                        }
                    } else {
                        success(snapshots)
                    }
                }
                Err(_) => Response::failure("sub-agent query failed; diagnostics withheld"),
            }
        }
        Request::Control { request } => {
            if let Err(error) = protocol::validate_control(&request) {
                return Response::failure(error);
            }
            // User authority applies ONLY to approvals explicitly assigned User.
            // Other controls remain scoped to main's direct children. Never call
            // control_subagents as main to approve an agent-assigned request.
            match shared
                .runtime
                .control_subagents_as_user(SESSION, ROOT, request)
            {
                Ok(mut results) => {
                    for result in &mut results {
                        redact_control(result);
                    }
                    success(results)
                }
                Err(_) => Response::failure("sub-agent control failed; diagnostics withheld"),
            }
        }
        Request::Status => success(Status {
            state: "running",
            pid: std::process::id(),
            session: SESSION,
            root_uid: ROOT,
            conversation: shared.root_conversation.clone(),
            active_subagents: shared.runtime.active_subagent_count(),
            root_running: shared.root.running.load(Ordering::Acquire),
            root_last_run_failed: shared.root.failed.load(Ordering::Acquire),
            root_runs: shared.root.runs.load(Ordering::Acquire),
            foreground_timeout_millis: frames::FOREGROUND_TIMEOUT.as_millis() as u64,
            tools: shared.runtime.tools().names(),
            pending_user_approvals: shared.runtime.pending_user_approvals(SESSION),
            outbox: shared.runtime.outbox_snapshot(),
        }),
        Request::Task {
            conversation,
            request,
        } => {
            if let Err(error) = protocol::validate_task(&request, conversation.as_deref()) {
                return Response::failure(error);
            }
            let slot = conversation.as_deref().unwrap_or(&shared.root_conversation);
            let store = shared.runtime.task_lists();
            let result = match request.action {
                TaskAction::List => store.view(slot),
                TaskAction::Add => store.add(
                    slot,
                    request.id,
                    request.content.unwrap_or_default(),
                    request
                        .status
                        .unwrap_or(lll_agent_loop::task_list::TaskStatus::Waiting),
                ),
                TaskAction::SetStatus => store.set_status(
                    slot,
                    request.id.as_deref().unwrap_or_default(),
                    request
                        .status
                        .unwrap_or(lll_agent_loop::task_list::TaskStatus::Waiting),
                ),
                TaskAction::Remove => store.remove(slot, request.id.as_deref().unwrap_or_default()),
                TaskAction::SetReminder => {
                    store.set_reminder(slot, request.every_rounds.unwrap_or(0))
                }
            };
            match result {
                Ok(view) => success(view),
                Err(error) => Response::failure(task_error(&error)),
            }
        }
        Request::ConversationReroll { conversation } => {
            let slot = conversation.as_deref().unwrap_or(&shared.root_conversation);
            if slot.trim().is_empty() || slot.len() > 256 || slot.chars().any(char::is_control) {
                return Response::failure("conversation must be nonempty and at most 256 bytes");
            }
            match shared.runtime.task_lists().advance_generation(slot) {
                Ok(generation) => success(serde_json::json!({
                    "conversation": slot,
                    "generation": generation,
                })),
                Err(_) => Response::failure("could not reroll the task list"),
            }
        }
        Request::Shutdown => success(serde_json::json!({"state":"stopping"})),
    }
}

#[derive(Serialize)]
struct Status {
    state: &'static str,
    pid: u32,
    session: &'static str,
    root_uid: &'static str,
    conversation: String,
    active_subagents: usize,
    root_running: bool,
    root_last_run_failed: bool,
    root_runs: u64,
    foreground_timeout_millis: u64,
    tools: Vec<String>,
    pending_user_approvals: Vec<ApprovalRequest>,
    outbox: OutboxSnapshot,
}

fn task_error(error: &TaskListError) -> &'static str {
    match error {
        TaskListError::Conflict(_) => "task list changed; retry with the current revision",
        TaskListError::NotFound(_) => "task not found",
        TaskListError::Invalid(_) => "invalid task request",
        TaskListError::State => "task list state is unavailable",
    }
}

fn redact_snapshot(snapshot: &mut SubAgentSnapshot) {
    if snapshot.error.is_some() {
        snapshot.error = Some("sub-agent did not finish; diagnostics withheld".into());
    }
}

fn redact_control(result: &mut ControlResult) {
    let Some(error) = result.error.as_deref() else {
        return;
    };
    // Exact, fixed manager diagnostics audited in subagent/control.rs and
    // approval.rs. Never forward provider/custom-tool errors or string prefixes.
    let safe = matches!(
        error,
        "sub-agent approval not found or not assigned to this actor"
            | "approval request is no longer pending"
            | "sub-agent is not waiting for approval"
            | "no pending approval is assigned to this actor"
            | "Completed sub-agents cannot be rerolled; send a message to continue"
            | "failed or canceled sub-agents must be rerolled before receiving messages"
            | "source is still stopping; retry reroll after its tools exit"
            | "sub-agent inbox limit reached"
            | "sub-agent record limit reached"
            | "runtime is stopping"
            | "parent agent is canceled"
            | "sub-agent is already running or stopping"
    );
    if !safe {
        result.error = Some("sub-agent control failed; diagnostics withheld".into());
    }
}

pub(super) fn client(args: ClientArgs, output: &mut impl Write) -> Result<(), String> {
    let request = match args.operation {
        ClientOperation::Dispatch { mut request, task } => {
            request.task = crate::read_prompt(task, MAX_TASK_BYTES)?;
            protocol::validate_dispatch(&request, MAX_TASK_BYTES)?;
            Request::Dispatch { request }
        }
        ClientOperation::Query { uid } => Request::Query { uid },
        ClientOperation::Control(request) => {
            protocol::validate_control(&request)?;
            Request::Control { request }
        }
        ClientOperation::Status => Request::Status,
        ClientOperation::Shutdown => Request::Shutdown,
    };
    let foreground = matches!(&request, Request::Dispatch { request } if !request.background);
    let control = matches!(&request, Request::Control { .. });
    let timeout = if foreground {
        frames::CLIENT_TIMEOUT
    } else {
        Duration::from_secs(15)
    };
    let response = exchange(args.socket, &request, timeout)?;
    let bytes = protocol::encode(&response, MAX_RESPONSE_BYTES - 1)?;
    output
        .write_all(&bytes)
        .and_then(|()| output.flush())
        .map_err(crate::output_error)?;
    let control_failed = control
        && response
            .result
            .as_ref()
            .and_then(|value| value.as_array())
            .is_some_and(|results| {
                results
                    .iter()
                    .any(|result| result.get("error").is_some_and(|error| !error.is_null()))
            });
    if !response.ok || control_failed {
        // Even a malicious same-UID replacement server cannot make us echo an
        // arbitrary provider diagnostic onto stderr.
        return Err("daemon operation did not succeed; see the JSON response".into());
    }
    Ok(())
}

/// Send one request to an already-running daemon. `None` is returned only when the
/// socket does not exist; an existing but invalid or refusing endpoint is an error.
pub(super) fn exchange_optional(
    socket_path: Option<PathBuf>,
    request: &Request,
    timeout: Duration,
) -> Result<Option<Response>, String> {
    let uid = socket::effective_uid()?;
    let path = socket::resolve(socket_path, uid)?;
    let Some(stream) = socket::connect_optional(path, uid)? else {
        return Ok(None);
    };
    exchange_stream(stream, request, timeout).map(Some)
}

pub(super) fn exchange(
    socket_path: Option<PathBuf>,
    request: &Request,
    timeout: Duration,
) -> Result<Response, String> {
    let uid = socket::effective_uid()?;
    let path = socket::resolve(socket_path, uid)?;
    let stream = socket::connect(path, uid)?;
    exchange_stream(stream, request, timeout)
}

fn exchange_stream(
    mut stream: std::os::unix::net::UnixStream,
    request: &Request,
    timeout: Duration,
) -> Result<Response, String> {
    let bytes = protocol::encode(request, MAX_REQUEST_BYTES - 1)?;
    frames::write_frame(&mut stream, &bytes).map_err(|_| "could not send the daemon request")?;
    let bytes = frames::read_frame(&mut stream, MAX_RESPONSE_BYTES, timeout)
        .map_err(|_| "daemon response is unavailable, timed out, or exceeds the frame limit")?;
    let response: Response =
        serde_json::from_slice(&bytes).map_err(|_| "invalid daemon response")?;
    if (response.ok && (response.result.is_none() || response.error.is_some()))
        || (!response.ok && (response.result.is_some() || response.error.is_none()))
    {
        return Err("invalid daemon response envelope".into());
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lll_agent_loop::model::FunctionCall;
    use lll_agent_loop::subagent::{
        ApprovalDecision, ApprovalStatus, ControlAction, ControlRequest, DispatchRequest,
        MessageDelivery, SubAgentStatus,
    };
    use lll_agent_loop::tools::ControlSubAgentTool;
    use lll_agent_loop::{
        AgentConfig, GenericAgent, Message, ModelClient, ModelFailure, Reply, Role, Tool, ToolCall,
        ToolContext, ToolResult, ToolSchema, Usage,
    };
    use serde_json::{json, Value};

    struct Protected(Arc<AtomicUsize>);
    impl Tool for Protected {
        fn schema(&self) -> ToolSchema {
            ToolSchema {
                name: "protected".into(),
                description: "test approval boundary".into(),
                parameters: json!({"type":"object","properties":{}}),
            }
        }
        fn requires_approval(&self) -> bool {
            true
        }
        fn execute(&self, _: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
            self.0.fetch_add(1, Ordering::AcqRel);
            Ok(ToolResult::ok(call, "approved execution"))
        }
    }

    struct ApprovalModel;
    fn tool_reply(name: &str, arguments: Value) -> Reply {
        Reply {
            message: Message::assistant_calls(
                None,
                vec![ToolCall {
                    id: "test-call".into(),
                    kind: "function".into(),
                    function: FunctionCall {
                        name: name.into(),
                        arguments: arguments.to_string(),
                    },
                }],
            ),
            usage: Usage::default(),
        }
    }
    impl ModelClient for ApprovalModel {
        fn complete(
            &self,
            messages: &[Message],
            _: &[Value],
            _: &AgentConfig,
        ) -> Result<Reply, ModelFailure> {
            let child = messages
                .iter()
                .any(|message| message.text().contains("delegated sub-agent"));
            let tool_done = messages.iter().any(|message| message.role == Role::Tool);
            if child && !tool_done {
                return Ok(tool_reply("protected", json!({})));
            }
            if !child && !tool_done {
                for message in messages.iter().rev() {
                    if let Ok(value) = serde_json::from_str::<Value>(message.text()) {
                        if let Some(approval) = value.pointer("/feedback/payload/approval") {
                            return Ok(tool_reply(
                                "control_sub_agent",
                                json!({
                                    "action":"approval", "uid":approval["uid"],
                                    "approval_id":approval["id"], "decision":"approve"
                                }),
                            ));
                        }
                    }
                }
            }
            Ok(Reply {
                message: Message::assistant("done"),
                usage: Usage::default(),
            })
        }
    }

    fn approval_fixture() -> (GenericAgent, Arc<Shared>, Arc<AtomicUsize>) {
        let executed = Arc::new(AtomicUsize::new(0));
        let agent = GenericAgent::builder(AgentConfig {
            subagent_tool_approval: true,
            subagent_timeout_millis: 3000,
            tool_timeout_millis: 2000,
            max_retries: 0,
            ..AgentConfig::default()
        })
        .model(Arc::new(ApprovalModel))
        .register(Protected(executed.clone()))
        .register(ControlSubAgentTool)
        .session(SESSION)
        .agent(ROOT)
        .build()
        .unwrap();
        let shared = Arc::new(Shared {
            runtime: agent.runtime().clone(),
            root_token: agent.agent().cancellation_token(),
            stop: Arc::new(AtomicBool::new(false)),
            root: Arc::new(supervisor::State::default()),
            clients: Mutex::new(HashMap::new()),
            dispatches: AtomicUsize::new(0),
            max_prompt_bytes: MAX_TASK_BYTES,
            root_conversation: "cli/test".into(),
        });
        (agent, shared, executed)
    }

    fn pending_approval(shared: &Shared, uid: &str) -> ApprovalRequest {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let child = shared
                .runtime
                .query_subagents(SESSION, ROOT, Some(uid))
                .unwrap()
                .pop()
                .unwrap();
            if let Some(approval) = child
                .approvals
                .into_iter()
                .find(|a| a.status == ApprovalStatus::Pending)
            {
                return approval;
            }
            assert!(Instant::now() < deadline, "approval did not arrive");
            thread::sleep(supervisor::POLL);
        }
    }

    fn decide(uid: &str, id: &str) -> Request {
        Request::Control {
            request: ControlRequest {
                uid: Some(uid.into()),
                action: ControlAction::Approval,
                defer_start: false,
                message: None,
                delivery: MessageDelivery::Inbox,
                approval_id: Some(id.into()),
                decision: Some(ApprovalDecision::Approve),
                reason: None,
            },
        }
    }

    fn wait_approved(shared: &Shared, uid: &str) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let child = shared
                .runtime
                .query_subagents(SESSION, ROOT, Some(uid))
                .unwrap()
                .pop()
                .unwrap();
            if child.status == SubAgentStatus::Completed {
                return;
            }
            assert!(Instant::now() < deadline, "approved child did not complete");
            thread::sleep(supervisor::POLL);
        }
    }

    #[test]
    fn ipc_user_control_approves_only_user_assignment_not_parent_impersonation() {
        let (agent, shared, executed) = approval_fixture();
        let user = execute(
            &shared,
            Request::Dispatch {
                request: DispatchRequest {
                    task: "user approval".into(),
                    approver: Some("user".into()),
                    ..DispatchRequest::default()
                },
            },
        );
        assert!(user.ok);
        let uid = user.result.as_ref().unwrap()["uid"].as_str().unwrap();
        let approval = pending_approval(&shared, uid);
        assert_eq!(shared.runtime.pending_user_approvals(SESSION).len(), 1);
        let approved = execute(&shared, decide(uid, &approval.id));
        assert!(approved.ok);
        assert!(approved.result.as_ref().unwrap()[0]["error"].is_null());
        wait_approved(&shared, uid);
        assert_eq!(executed.load(Ordering::Acquire), 1);

        let parent = execute(
            &shared,
            Request::Dispatch {
                request: DispatchRequest {
                    task: "default parent approval".into(),
                    ..DispatchRequest::default()
                },
            },
        );
        assert!(parent.ok);
        let uid = parent.result.as_ref().unwrap()["uid"].as_str().unwrap();
        let approval = pending_approval(&shared, uid);
        let refused = execute(&shared, decide(uid, &approval.id));
        assert!(refused.ok); // batch envelope succeeds; target reports policy error
        assert_eq!(
            refused.result.as_ref().unwrap()[0]["error"],
            "sub-agent approval not found or not assigned to this actor"
        );
        assert_eq!(executed.load(Ordering::Acquire), 1);

        // Root remains the actual agent approver. Only its own supervisor/model
        // turn invokes control_sub_agent as main, never a socket actor override.
        let root = supervisor::start(agent, shared.stop.clone(), shared.root.clone()).unwrap();
        wait_approved(&shared, uid);
        assert_eq!(executed.load(Ordering::Acquire), 2);
        assert!(shared.root.runs.load(Ordering::Acquire) >= 1);
        shared.request_stop();
        shared.runtime.cancel_all_subagents();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !root.is_finished() && Instant::now() < deadline {
            thread::sleep(supervisor::POLL);
        }
        assert!(root.is_finished());
        root.join().unwrap();
    }

    #[test]
    fn only_exact_audited_manager_errors_are_forwarded() {
        let mut result = ControlResult {
            uid: "agent-1".into(),
            status: SubAgentStatus::Failure,
            task_uid: None,
            new_uid: None,
            skipped: false,
            error: Some("provider secret and task text".into()),
        };
        redact_control(&mut result);
        assert_eq!(
            result.error.as_deref(),
            Some("sub-agent control failed; diagnostics withheld")
        );
        result.error = Some("approval request is no longer pending".into());
        redact_control(&mut result);
        assert_eq!(
            result.error.as_deref(),
            Some("approval request is no longer pending")
        );
        result.error = Some("approval request is no longer pending: private suffix".into());
        redact_control(&mut result);
        assert_eq!(
            result.error.as_deref(),
            Some("sub-agent control failed; diagnostics withheld")
        );
    }
}

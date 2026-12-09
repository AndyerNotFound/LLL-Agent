mod turn;

pub use self::turn::RunStreamEvent;

use crate::config::AgentConfig;
use crate::feedback::Feedback;
use crate::inbox::{Inbox, TaskSnapshot, TaskStatusUpdate};
use crate::model::{Message, ModelClient, Role, Usage};
use crate::network::{NetworkClient, NetworkError, StrictSecurityMode};
use crate::optimization::{GoalReport, GoalState, Optimizer};
use crate::outbox::{
    Outbox, OutboxAdmission, OutboxLane, OutboxLimits, OutboxRequest, WorkerAdmission,
};
use crate::task::{TaskKind, TaskMode, TaskState, TaskStore};
use crate::task_list::TaskListStore;
use crate::tool::{ApprovalHandler, AutoApprove, CancellationToken, ToolContext, ToolRegistry};
use std::collections::{HashMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Outcome of admitting a background task.
///
/// `reused` marks a dispatch whose idempotency key matched an existing task: the UID
/// points at the already-running work and no second copy was started.
#[derive(Clone, Debug)]
pub struct TaskDispatch {
    pub uid: String,
    pub reused: bool,
}

/// Immutable description of one background dispatch.
///
/// Bundled so dispatch stays a single call instead of growing a long positional
/// argument list, and so a host can build a spec once and reuse it.
#[derive(Clone, Debug)]
pub struct TaskSpec {
    pub kind: TaskKind,
    pub mode: TaskMode,
    pub label: String,
    /// Empty means "always start a new task".
    pub idempotency_key: String,
    /// Deliver the terminal record to the parent's ordinary inbox.
    pub notify_parent: bool,
    pub agent_uid: Option<String>,
    /// How a sub-agent round joins the outbox. `Queue` waits for a permit; `Try` is the
    /// control-plane shape that refuses instead of queueing.
    pub admission: OutboxAdmission,
}

impl TaskSpec {
    pub fn new(kind: TaskKind, mode: TaskMode, label: impl Into<String>) -> Self {
        Self {
            kind,
            mode,
            label: label.into(),
            idempotency_key: String::new(),
            notify_parent: true,
            agent_uid: None,
            admission: OutboxAdmission::Queue,
        }
    }

    pub fn with_idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = key.into();
        self
    }

    pub fn with_agent_uid(mut self, uid: impl Into<String>) -> Self {
        self.agent_uid = Some(uid.into());
        self
    }

    pub fn with_parent_notification(mut self, enabled: bool) -> Self {
        self.notify_parent = enabled;
        self
    }

    pub fn with_admission(mut self, admission: OutboxAdmission) -> Self {
        self.admission = admission;
        self
    }
}

#[derive(Clone)]
pub struct AgentRuntime {
    inner: Arc<RuntimeInner>,
}

struct RuntimeInner {
    config: AgentConfig,
    network: OnceLock<Result<NetworkClient, NetworkError>>,
    security: StrictSecurityMode,
    model: Arc<dyn ModelClient>,
    tools: ToolRegistry,
    tasks: TaskStore,
    inbox: Inbox,
    feedback: Feedback,
    approval: Arc<dyn ApprovalHandler>,
    subagents: crate::subagent::Supervisor,
    active_background: Arc<AtomicUsize>,
    active_subagents: Arc<AtomicUsize>,
    task_slots: Mutex<()>,
    task_cancellations: Arc<Mutex<HashMap<String, CancellationToken>>>,
    background_pool: threadpool::ThreadPool,
    tool_pool: threadpool::ThreadPool,
    /// Ordered admission shared by the root loop and every managed child. The tool lane
    /// bounds bodies and the sub-agent lane bounds dispatched rounds.
    outbox: Outbox,
    task_lists: TaskListStore,
    /// Maps a root address to its opaque conversation slot. Sub-agents use their stable
    /// agent UID directly, so a reroll naturally gets a fresh task list.
    conversation_slots: Mutex<HashMap<(String, String), String>>,
}

impl AgentRuntime {
    pub fn new(config: AgentConfig, model: Arc<dyn ModelClient>, tools: ToolRegistry) -> Self {
        Self::with_components(
            config,
            model,
            tools,
            TaskStore::new(),
            Inbox::new(),
            Arc::new(AutoApprove),
        )
    }

    pub fn with_components(
        config: AgentConfig,
        model: Arc<dyn ModelClient>,
        tools: ToolRegistry,
        tasks: TaskStore,
        inbox: Inbox,
        approval: Arc<dyn ApprovalHandler>,
    ) -> Self {
        Self::with_components_and_task_lists(
            config,
            model,
            tools,
            tasks,
            inbox,
            approval,
            TaskListStore::memory(),
        )
    }

    /// Build a runtime with an explicit task-list store. Hosts that want persistence use
    /// [`TaskListStore::open`]; library embeddings keep the default in-memory store.
    pub fn with_components_and_task_lists(
        config: AgentConfig,
        model: Arc<dyn ModelClient>,
        tools: ToolRegistry,
        tasks: TaskStore,
        inbox: Inbox,
        approval: Arc<dyn ApprovalHandler>,
        task_lists: TaskListStore,
    ) -> Self {
        let background_workers = config.background_worker_threads.max(1);
        let tool_workers = config.max_tool_parallelism.max(1);
        let outbox = Outbox::with_limits(OutboxLimits {
            tool: tool_workers,
            subagent: config.max_subagent_parallelism,
            compaction: config.max_compaction_parallelism,
            per_tool: config.tool_parallel_limits.clone(),
        });
        let feedback = Feedback::with_priority(inbox.priority.clone());
        Self {
            inner: Arc::new(RuntimeInner {
                security: StrictSecurityMode::new(config.network.strict_security),
                network: OnceLock::new(),
                config,
                model,
                tools,
                tasks,
                inbox,
                feedback,
                approval,
                subagents: crate::subagent::Supervisor::default(),
                active_background: Arc::new(AtomicUsize::new(0)),
                active_subagents: Arc::new(AtomicUsize::new(0)),
                task_slots: Mutex::new(()),
                task_cancellations: Arc::new(Mutex::new(HashMap::new())),
                background_pool: threadpool::ThreadPool::new(background_workers),
                tool_pool: threadpool::ThreadPool::new(tool_workers),
                outbox,
                task_lists,
                conversation_slots: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn task_lists(&self) -> &TaskListStore {
        &self.inner.task_lists
    }

    /// Bind a root conversation address to its persistent task-list slot. Sub-agent
    /// addresses never need this call: their stable agent UID is the slot.
    pub fn register_conversation(
        &self,
        session_id: &str,
        agent_id: &str,
        slot: &str,
    ) -> Result<(), String> {
        if slot.trim().is_empty() || slot.len() > 256 || slot.chars().any(char::is_control) {
            return Err("conversation must be nonempty and at most 256 bytes".into());
        }
        self.inner
            .conversation_slots
            .lock()
            .map_err(|_| "conversation registry is unavailable".to_string())?
            .insert((session_id.into(), agent_id.into()), slot.into());
        Ok(())
    }

    /// Resolve the task-list slot for an address. A root registered by the builder wins;
    /// every other address (notably a sub-agent UID) is its own slot.
    pub fn task_list_slot(&self, session_id: &str, agent_id: &str) -> String {
        self.inner
            .conversation_slots
            .lock()
            .ok()
            .and_then(|slots| slots.get(&(session_id.into(), agent_id.into())).cloned())
            .unwrap_or_else(|| agent_id.to_owned())
    }

    pub fn config(&self) -> &AgentConfig {
        &self.inner.config
    }

    pub fn tasks(&self) -> &TaskStore {
        &self.inner.tasks
    }

    /// Lazily initialized once; malformed transport settings fail closed.
    pub fn network(&self) -> Result<&NetworkClient, NetworkError> {
        self.inner
            .network
            .get_or_init(|| {
                NetworkClient::with_security_mode(
                    self.inner.config.network.clone(),
                    self.inner.security.clone(),
                )
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Host security-module hook, shared by all model/tool network adapters.
    pub fn security_mode(&self) -> StrictSecurityMode {
        self.inner.security.clone()
    }

    pub fn inbox(&self) -> &Inbox {
        &self.inner.inbox
    }

    /// Shared virtual clock and host-controlled observations for this runtime's loops.
    pub fn feedback(&self) -> &Feedback {
        &self.inner.feedback
    }

    pub fn tools(&self) -> &ToolRegistry {
        &self.inner.tools
    }

    pub fn model(&self) -> &Arc<dyn ModelClient> {
        &self.inner.model
    }

    pub fn active_background_count(&self) -> usize {
        self.inner.active_background.load(Ordering::Acquire)
    }

    pub fn active_subagent_count(&self) -> usize {
        self.inner.active_subagents.load(Ordering::Acquire)
    }

    pub(crate) fn tool_pool(&self) -> &threadpool::ThreadPool {
        &self.inner.tool_pool
    }

    /// Ordered admission shared by the root loop and every managed child.
    ///
    /// Callers take a permit after approval and after the foreground/background decision:
    /// an approval wait must never hold capacity another agent needs.
    pub fn outbox(&self) -> &Outbox {
        &self.inner.outbox
    }

    /// Free permits in the shared tool lane.
    pub fn available_tool_slots(&self) -> usize {
        self.inner.outbox.available(OutboxLane::Tool)
    }

    /// Point-in-time outbox state, including the queue in grant order.
    pub fn outbox_snapshot(&self) -> crate::outbox::OutboxSnapshot {
        self.inner.outbox.snapshot()
    }

    pub(crate) fn subagent_supervisor(&self) -> &crate::subagent::Supervisor {
        &self.inner.subagents
    }

    pub(crate) fn task_worker_active(&self, uid: &str) -> bool {
        // Terminal task state alone does not prove an uncooperative worker exited.
        self.inner
            .task_cancellations
            .lock()
            .map(|tokens| tokens.contains_key(uid))
            .unwrap_or(true)
    }

    pub fn authorize(
        &self,
        context: &ToolContext,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> bool {
        if let Some(decision) = self
            .inner
            .subagents
            .authorize(self, context, tool_name, &arguments)
        {
            return decision;
        }
        self.inner.approval.approve(&crate::tool::ToolApproval {
            session_id: context.session_id.clone(),
            agent_id: context.agent_id.clone(),
            depth: context.depth,
            tool_name: tool_name.into(),
            arguments,
        })
    }

    pub fn new_loop(
        &self,
        session_id: impl Into<String>,
        agent_id: impl Into<String>,
        depth: usize,
        foreground: bool,
    ) -> AgentLoop {
        AgentLoop::new(
            self.clone(),
            session_id.into(),
            agent_id.into(),
            depth,
            foreground,
        )
    }

    pub fn new_loop_with_cancellation(
        &self,
        session_id: impl Into<String>,
        agent_id: impl Into<String>,
        depth: usize,
        foreground: bool,
        cancellation: CancellationToken,
    ) -> AgentLoop {
        AgentLoop::new_with_cancellation(
            self.clone(),
            session_id.into(),
            agent_id.into(),
            depth,
            foreground,
            cancellation,
        )
    }

    /// Dispatch a background job without deduplication.
    pub fn spawn_task<F>(
        &self,
        session_id: impl Into<String>,
        parent_agent_id: impl Into<String>,
        spec: TaskSpec,
        work: F,
    ) -> Result<String, String>
    where
        F: FnOnce(TaskHandle) -> Result<String, String> + Send + 'static,
    {
        self.dispatch_task(session_id, parent_agent_id, spec, work)
            .map(|dispatch| dispatch.uid)
    }

    /// Dispatch a background job, reusing an existing task when the spec's idempotency key
    /// matches.
    ///
    /// A reused dispatch consumes no task slot and does not re-run the work; the caller
    /// receives the original UID so the model keeps querying the same handle.
    pub fn dispatch_task<F>(
        &self,
        session_id: impl Into<String>,
        parent_agent_id: impl Into<String>,
        spec: TaskSpec,
        work: F,
    ) -> Result<TaskDispatch, String>
    where
        F: FnOnce(TaskHandle) -> Result<String, String> + Send + 'static,
    {
        let session_id: String = session_id.into();
        let parent_agent_id: String = parent_agent_id.into();
        let TaskSpec {
            kind,
            mode,
            label,
            idempotency_key,
            notify_parent,
            agent_uid,
            admission,
        } = spec;

        // Serialize admission so concurrent loops cannot exceed the cap and two identical
        // keys racing in cannot both start work.
        let _slots = self
            .inner
            .task_slots
            .lock()
            .map_err(|_| "task admission lock poisoned")?;

        if let Some(existing) =
            self.inner
                .tasks
                .find_by_key(&session_id, &parent_agent_id, &idempotency_key)
        {
            return Ok(TaskDispatch {
                uid: existing.uid,
                reused: true,
            });
        }

        if self.active_background_count() >= self.inner.config.max_background_tasks {
            return Err(format!(
                "background task limit {} reached",
                self.inner.config.max_background_tasks
            ));
        }
        // A sub-agent round joins the outbox instead of being refused. The lane request
        // is built before the record exists so a `Try` probe can still leave no ghost.
        let lane = (kind == TaskKind::SubAgent).then(|| {
            let name = agent_uid.clone().unwrap_or_else(|| label.clone());
            OutboxRequest::subagent(name).with_owner(session_id.clone(), parent_agent_id.clone())
        });
        if admission == OutboxAdmission::Try
            && lane
                .as_ref()
                .is_some_and(|request| !self.inner.outbox.admits(request))
        {
            return Err(format!(
                "sub-agent limit {} reached",
                self.inner.config.max_subagent_parallelism
            ));
        }

        let (record, created) = self.inner.tasks.create_with_key(
            kind,
            mode,
            session_id,
            parent_agent_id,
            label,
            idempotency_key,
        );
        if !created {
            return Ok(TaskDispatch {
                uid: record.uid,
                reused: true,
            });
        }
        // A dispatch issued from inside an admitted sub-agent inherits that permit:
        // queueing for a second one would deadlock a parent that waits for its child.
        let lane = lane.map(|request| {
            if crate::outbox::permits_held_here(OutboxLane::SubAgent) {
                WorkerAdmission::Inherited
            } else {
                WorkerAdmission::Queue(request)
            }
        });
        let uid = record.uid.clone();
        let _ = self.inner.tasks.update(&uid, |task| {
            task.notify_parent = notify_parent;
            task.agent_uid = agent_uid;
        });

        let cancellation = CancellationToken::default();
        // A queued round is still bounded by the sub-agent budget: waiting longer than
        // the round itself could run is pointless, and a cancelled parent must not leave
        // a worker parked in the lane forever.
        let subagent_budget = self.inner.config.subagent_timeout_millis;
        let lane_cancellation = if subagent_budget == 0 {
            cancellation.clone()
        } else {
            cancellation.with_timeout(Duration::from_millis(subagent_budget))
        };
        {
            let mut cancellations = self
                .inner
                .task_cancellations
                .lock()
                .map_err(|_| "task cancellation lock poisoned")?;
            cancellations.insert(uid.clone(), cancellation.clone());
        }
        self.inner.active_background.fetch_add(1, Ordering::AcqRel);
        if kind == TaskKind::SubAgent {
            self.inner.active_subagents.fetch_add(1, Ordering::AcqRel);
        }

        let handle = TaskHandle {
            uid: uid.clone(),
            kind,
            mode,
            session_id: record.session_id.clone(),
            parent_agent_id: record.parent_agent_id.clone(),
            status_limit: self.inner.config.task_status_queue_limit,
            store: self.inner.tasks.clone(),
            inbox: self.inner.inbox.clone(),
            cancellation: cancellation.clone(),
        };
        let task_handle = handle.clone();
        let pool = self.inner.background_pool.clone();
        let active_background = self.inner.active_background.clone();
        let active_subagents = self.inner.active_subagents.clone();
        let tasks = self.inner.tasks.clone();
        let cancellation_map = self.inner.task_cancellations.clone();
        let worker_uid = uid.clone();
        // Capture the permit before spawning: dropping a rejected spawn closure
        // must release its counters too. Managed child loops have their own bounded
        // threads, so foreground nesting/approval cannot exhaust the job pool.
        let permit = ActiveTaskPermit {
            background: active_background,
            subagents: (kind == TaskKind::SubAgent).then_some(active_subagents),
        };
        let worker_runtime = (kind == TaskKind::SubAgent).then(|| self.clone());
        let outbox = self.inner.outbox.clone();
        let lane_name = lane
            .as_ref()
            .map(|admission| match admission {
                WorkerAdmission::Queue(request) => request.name.clone(),
                WorkerAdmission::Inherited => worker_uid.clone(),
            })
            .unwrap_or_else(|| worker_uid.clone());
        let worker = move || {
            'run: {
                // A sub-agent round holds its lane permit for the whole run, so the record
                // stays `Queued` until the outbox admits it. Detached work already holds
                // its tool-lane permit inside the closure and skips this block.
                let _lane = match lane
                    .as_ref()
                    .map(|admission| admission.acquire(&outbox, &lane_cancellation))
                {
                    Some(Ok(permit)) => permit,
                    Some(Err(error)) => {
                        let _ =
                            tasks.update(&worker_uid, |task| task.fail(error.message(&lane_name)));
                        task_handle.publish_current();
                        break 'run;
                    }
                    None => None,
                };
                if cancellation.is_cancelled() {
                    let _ = tasks.update(&worker_uid, |task| {
                        task.cancel("cancelled before execution")
                    });
                    task_handle.publish_current();
                } else {
                    let _ = tasks.update(&worker_uid, |task| {
                        if !task.is_done() {
                            task.set_state(TaskState::Running);
                        }
                    });
                    task_handle.publish_current();
                    let outcome = catch_unwind(AssertUnwindSafe(|| work(task_handle.clone())));
                    match outcome {
                        Ok(Ok(result)) => {
                            let _ = tasks.update(&worker_uid, |task| {
                                if !task.is_done() {
                                    task.complete(result);
                                }
                            });
                        }
                        Ok(Err(error)) => {
                            let _ = tasks.update(&worker_uid, |task| {
                                if !task.is_done() {
                                    task.fail(error);
                                }
                            });
                        }
                        Err(_) => {
                            let _ = tasks.update(&worker_uid, |task| {
                                if !task.is_done() {
                                    task.fail("background task panicked");
                                }
                            });
                        }
                    }
                    task_handle.publish_current();
                }
            }
            if let Ok(mut tokens) = cancellation_map.lock() {
                tokens.remove(&worker_uid);
            }
            drop(permit);
            if let Some(runtime) = worker_runtime {
                runtime
                    .subagent_supervisor()
                    .worker_exited(&runtime, &worker_uid);
            }
        };
        if kind == TaskKind::SubAgent {
            if std::thread::Builder::new()
                .name("lll-subagent".into())
                .spawn(worker)
                .is_err()
            {
                if let Ok(mut tokens) = self.inner.task_cancellations.lock() {
                    tokens.remove(&uid);
                }
                let _ = self
                    .inner
                    .tasks
                    .update(&uid, |task| task.fail("could not start sub-agent worker"));
                handle.publish_current();
                return Err("could not start sub-agent worker".into());
            }
        } else {
            pool.execute(worker);
        }

        Ok(TaskDispatch { uid, reused: false })
    }

    /// Cancel a task only when it belongs to the caller's session and was dispatched by it.
    pub fn cancel_task(
        &self,
        session_id: &str,
        parent_agent_id: &str,
        uid: &str,
        reason: &str,
    ) -> Result<(), String> {
        let record = self
            .inner
            .tasks
            .get(uid)
            .ok_or_else(|| "task not found".to_string())?;
        if record.session_id != session_id || record.parent_agent_id != parent_agent_id {
            return Err("task not found or not accessible to this parent agent".into());
        }
        if record.is_done() {
            return Ok(());
        }
        let token = self
            .inner
            .task_cancellations
            .lock()
            .map_err(|_| "task cancellation lock poisoned")?
            .get(uid)
            .cloned();
        // Publish the terminal state before waking the cooperative worker. If
        // the token is signalled first, its immediate Err("cancelled") can race
        // this update and permanently publish Failed instead of Cancelled.
        let _ = self.inner.tasks.update(uid, |task| {
            if !task.is_done() {
                task.cancel(reason);
            }
        });
        if let Some(token) = token {
            token.cancel();
        }
        if let Some(task) = self.inner.tasks.get(uid) {
            TaskHandle {
                uid: uid.to_owned(),
                kind: task.kind,
                mode: task.mode,
                session_id: task.session_id.clone(),
                parent_agent_id: task.parent_agent_id.clone(),
                status_limit: self.inner.config.task_status_queue_limit,
                store: self.inner.tasks.clone(),
                inbox: self.inner.inbox.clone(),
                cancellation: CancellationToken::default(),
            }
            .publish_current();
        }
        Ok(())
    }

    /// Legacy host helper returning the per-execution task UID. New callers
    /// should use dispatch_subagent, which returns a stable agent UID as well.
    pub fn spawn_subagent(
        &self,
        context: &ToolContext,
        prompt: String,
        name: String,
    ) -> Result<String, String> {
        self.dispatch_subagent(
            context,
            crate::subagent::DispatchRequest {
                task: prompt,
                name: Some(name),
                ..crate::subagent::DispatchRequest::default()
            },
        )?
        .task_uid
        .ok_or_else(|| "sub-agent task was not admitted".into())
    }
}

struct ActiveTaskPermit {
    background: Arc<AtomicUsize>,
    subagents: Option<Arc<AtomicUsize>>,
}

impl Drop for ActiveTaskPermit {
    fn drop(&mut self) {
        self.background.fetch_sub(1, Ordering::AcqRel);
        if let Some(subagents) = &self.subagents {
            subagents.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Writer handle for one background task.
///
/// `publish_current` is the single place that decides which inbox channel a task uses:
/// poll tasks refresh a pull snapshot, linear tasks push in-flight status updates, and a
/// terminal state always becomes one ordinary message regardless of mode.
#[derive(Clone)]
pub struct TaskHandle {
    uid: String,
    kind: TaskKind,
    mode: TaskMode,
    session_id: String,
    parent_agent_id: String,
    status_limit: usize,
    store: TaskStore,
    inbox: Inbox,
    cancellation: CancellationToken,
}

impl TaskHandle {
    pub fn uid(&self) -> &str {
        &self.uid
    }

    pub fn kind(&self) -> TaskKind {
        self.kind
    }

    pub fn mode(&self) -> TaskMode {
        self.mode
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn parent_agent_id(&self) -> &str {
        &self.parent_agent_id
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    /// Record a state change. Terminal states win over progress, and later updates are
    /// ignored once a task is finished.
    pub fn update(&self, state: TaskState, result: impl Into<String>, note: Option<String>) {
        let result = result.into();
        let _ = self.store.update(&self.uid, |task| {
            if task.is_done() {
                return;
            }
            if let Some(note) = note {
                task.note(note);
            }
            match state {
                TaskState::Completed => task.complete(result),
                TaskState::Failed => task.fail(result),
                TaskState::Cancelled => task.cancel(result),
                TaskState::Queued | TaskState::Running => {
                    task.set_state(state);
                    task.set_result(result);
                }
            }
        });
        self.publish_current();
    }

    pub fn note(&self, text: impl Into<String>) {
        let _ = self.store.update(&self.uid, |task| task.note(text));
        self.publish_current();
    }

    fn publish_current(&self) {
        let Some(record) = self.store.get(&self.uid) else {
            return;
        };
        let snapshot = TaskSnapshot::from(&record);
        if record.is_done() {
            if record.notify_parent {
                self.inbox
                    .publish_terminal_for_agent(snapshot, record.agent_uid.as_deref());
            } else if record.mode == TaskMode::Poll {
                self.inbox.publish_snapshot(snapshot);
            }
            return;
        }
        match record.mode {
            TaskMode::Poll => {
                self.inbox.publish_snapshot(snapshot);
            }
            TaskMode::Linear => {
                self.inbox.publish_status(
                    TaskStatusUpdate {
                        uid: snapshot.uid,
                        session_id: snapshot.session_id,
                        agent_id: snapshot.parent_agent_id,
                        state: snapshot.state,
                        revision: snapshot.revision,
                        note: record.notes.last().cloned(),
                        result: snapshot.result,
                        error: snapshot.error,
                    },
                    self.status_limit,
                );
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    Completed,
    MaxSteps,
    Aborted,
    Error,
}

#[derive(Clone, Debug)]
pub struct RunResult {
    pub status: RunStatus,
    pub session_id: String,
    pub agent_id: String,
    pub output: String,
    pub error: Option<String>,
    pub steps: usize,
    pub retries: usize,
    pub usage: Usage,
    pub messages: Vec<Message>,
    /// One entry per successful compaction during this run, in order.
    pub compactions: Vec<crate::compaction::CompactionReport>,
}

/// Runtime-free checkpoint: idle children do not retain an Arc back into their
/// supervisor. Only fully committed exchanges are shared with reroll.
#[derive(Clone)]
pub(crate) struct LoopCheckpoint {
    pub(crate) messages: Vec<Message>,
    pending: VecDeque<Message>,
    deferred_input: bool,
    has_system_prompt: bool,
    observed_tokens: usize,
    turn_id: u64,
    compaction: Option<crate::compaction::Compaction>,
}

/// One low-priority task-list note included at the tail of a prompt.
#[derive(Clone, Debug)]
pub(crate) struct TaskNote {
    pub(crate) content: String,
    pub(crate) generation: u64,
    pub(crate) revision: u64,
    pub(crate) kind: crate::task_list::TaskListNoteKind,
}

impl LoopCheckpoint {
    pub(crate) fn replace_system_prompt(&mut self, prompt: &str) {
        if self.has_system_prompt && !self.messages.is_empty() {
            self.messages[0] = Message::system(prompt);
        } else {
            // Inserting shifts every later index, which would move `tail_start` past
            // the region it describes, so an installed prefix is dropped instead.
            self.messages.insert(0, Message::system(prompt));
            self.has_system_prompt = true;
            self.compaction = None;
        }
    }
}

pub struct AgentLoop {
    runtime: AgentRuntime,
    config: AgentConfig,
    session_id: String,
    agent_id: String,
    depth: usize,
    foreground: bool,
    messages: Vec<Message>,
    pending: VecDeque<Message>,
    deferred_input: bool,
    has_system_prompt: bool,
    observed_tokens: usize,
    turn_id: u64,
    cancellation: CancellationToken,
    optimizer: Option<Optimizer>,
    /// Installed outgoing prefix. The local transcript stays complete; this only
    /// replaces what the next request carries.
    compaction: Option<crate::compaction::Compaction>,
    /// A compaction the run has reserved a place for and will perform after the tool
    /// batch it was queued behind.
    pending_compaction: Option<turn::PendingCompaction>,
    task_slot: String,
    task_notes: VecDeque<TaskNote>,
    task_list_steps: u32,
    task_list_seen: Option<(u64, u64)>,
}

impl AgentLoop {
    fn new(
        runtime: AgentRuntime,
        session_id: String,
        agent_id: String,
        depth: usize,
        foreground: bool,
    ) -> Self {
        Self::new_with_cancellation(
            runtime,
            session_id,
            agent_id,
            depth,
            foreground,
            CancellationToken::default(),
        )
    }

    fn new_with_cancellation(
        runtime: AgentRuntime,
        session_id: String,
        agent_id: String,
        depth: usize,
        foreground: bool,
        cancellation: CancellationToken,
    ) -> Self {
        let preset = runtime.subagent_supervisor().register_root(
            &runtime,
            &session_id,
            &agent_id,
            depth,
            &cancellation,
        );
        let task_slot = runtime.task_list_slot(&session_id, &agent_id);
        let optimizer = preset.config.self_optimization.then(Optimizer::default);
        Self {
            runtime,
            config: preset.config,
            session_id,
            agent_id,
            depth,
            foreground,
            messages: Vec::new(),
            pending: VecDeque::new(),
            deferred_input: false,
            has_system_prompt: false,
            observed_tokens: 0,
            turn_id: 0,
            cancellation,
            optimizer,
            compaction: None,
            pending_compaction: None,
            task_slot,
            task_notes: VecDeque::new(),
            task_list_steps: 0,
            task_list_seen: None,
        }
    }

    pub fn set_system_prompt(&mut self, prompt: impl Into<String>) {
        let prompt = prompt.into();
        self.runtime
            .subagent_supervisor()
            .set_prompt(&self.session_id, &self.agent_id, &prompt);
        self.messages.retain(|message| message.role != Role::System);
        self.messages.insert(0, Message::system(prompt));
        self.has_system_prompt = true;
        // The installed prefix is indexed against the old transcript; replaying it
        // after the head moved would cut the wrong region, so it is dropped instead.
        self.compaction = None;
        self.discard_pending_compaction();
        if let Some(optimizer) = &mut self.optimizer {
            optimizer.mark_history_gap();
        }
    }

    /// Track one goal across runs and context compactions. The read-only host probe runs
    /// on the agent thread outside inbox locks. Returns false if optimization is disabled.
    pub fn track_goal(&mut self, probe: impl Fn() -> GoalState + Send + Sync + 'static) -> bool {
        if let Some(optimizer) = &mut self.optimizer {
            optimizer.track_goal(self.config.max_world_states, probe);
            true
        } else {
            false
        }
    }

    /// The first verified achievement of the current goal, if any.
    pub fn goal_report(&self) -> Option<&GoalReport> {
        self.optimizer.as_ref().and_then(Optimizer::report)
    }

    pub(crate) fn append_preset_messages(&mut self, messages: Vec<Message>) {
        self.messages.extend(messages);
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// Messages that stand in for the compacted prefix, if a compaction is installed.
    ///
    /// Empty when nothing has been compacted. These are sent ahead of the retained tail
    /// and are never part of the local transcript.
    pub fn prefix_messages(&self) -> &[Message] {
        match &self.compaction {
            Some(compaction) => compaction.prefix.as_slice(),
            None => &[],
        }
    }

    /// Index into [`Self::messages`] where the outgoing view resumes.
    ///
    /// Without an installed compaction this is the system prompt length, so the whole
    /// transcript is sent and the legacy behavior is unchanged.
    pub fn retained_start(&self) -> usize {
        let head = usize::from(self.has_system_prompt);
        let start = self
            .compaction
            .as_ref()
            .map_or(head, |compaction| compaction.tail_start.max(head));
        // A prefix is indexed against the transcript it was built from. A host that
        // rewrote the transcript in place would otherwise make this slice panic.
        start.min(self.messages.len())
    }

    /// The installed compaction, including what it replaced and its report.
    pub fn compaction(&self) -> Option<&crate::compaction::CompactionReport> {
        self.compaction
            .as_ref()
            .map(|compaction| &compaction.report)
    }

    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    pub(crate) fn checkpoint(&self) -> LoopCheckpoint {
        LoopCheckpoint {
            messages: self.messages.clone(),
            pending: self.pending.clone(),
            deferred_input: self.deferred_input,
            has_system_prompt: self.has_system_prompt,
            observed_tokens: self.observed_tokens,
            turn_id: self.turn_id,
            compaction: self.compaction.clone(),
        }
    }

    pub(crate) fn restore_checkpoint(&mut self, checkpoint: LoopCheckpoint) {
        // A reservation belongs to the transcript it was taken against.
        self.discard_pending_compaction();
        self.messages = checkpoint.messages;
        self.pending = checkpoint.pending;
        self.deferred_input = checkpoint.deferred_input;
        self.has_system_prompt = checkpoint.has_system_prompt;
        self.observed_tokens = checkpoint.observed_tokens;
        self.turn_id = checkpoint.turn_id;
        self.compaction = checkpoint.compaction;
        if let Some(optimizer) = &mut self.optimizer {
            optimizer.mark_history_gap();
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn agent_id(&self) -> &str {
        &self.agent_id
    }

    /// Opaque task-list slot for this loop's conversation.
    pub fn task_slot(&self) -> &str {
        &self.task_slot
    }

    /// Select the route the next request goes to.
    ///
    /// A router resolves the route from `AgentConfig::model` on every request, so
    /// switching here changes the next turn without touching the transcript. The
    /// name is checked against the routes the client offers: a typo must not
    /// silently send a turn to the default route, because that would answer with
    /// a different model's output under a name the user thinks they chose.
    ///
    /// Returns whether the route was accepted. A client with no routes at all —
    /// a single configured endpoint — refuses every name.
    pub fn set_model(&mut self, name: &str) -> bool {
        let routes = self.runtime.model().available_routes();
        if !routes.iter().any(|route| route == name) {
            return false;
        }
        self.config.model = name.to_owned();
        true
    }

    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    pub fn abort(&self) {
        self.cancellation.cancel();
    }

    pub fn is_aborted(&self) -> bool {
        self.cancellation.is_cancelled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compaction::RetainRule;
    use crate::feedback::{FeedbackAction, FeedbackDelivery, FeedbackSignal, FeedbackSpec};
    use crate::model::{FunctionCall, ModelFailure, ModelFailureKind, Reply, ToolCall};
    use crate::tool::ToolRegistry;
    use serde_json::Value;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::thread;
    use std::time::Duration;

    /// Captures the prompt it was given, then answers without tool calls.
    struct RecordingModel {
        seen: Mutex<Vec<Vec<Message>>>,
    }

    impl RecordingModel {
        fn new() -> Self {
            Self {
                seen: Mutex::new(Vec::new()),
            }
        }

        fn last_prompt(&self) -> Vec<Message> {
            self.seen
                .lock()
                .expect("recording model poisoned")
                .last()
                .cloned()
                .unwrap_or_default()
        }
    }

    impl ModelClient for RecordingModel {
        fn complete(
            &self,
            messages: &[Message],
            _: &[Value],
            _: &AgentConfig,
        ) -> Result<Reply, ModelFailure> {
            self.seen
                .lock()
                .expect("recording model poisoned")
                .push(messages.to_vec());
            Ok(Reply {
                message: Message::assistant("ack"),
                usage: Usage::default(),
            })
        }
    }

    fn runtime_with(model: Arc<RecordingModel>, config: AgentConfig) -> AgentRuntime {
        AgentRuntime::new(config, model, ToolRegistry::new())
    }

    /// Records which route each request was asked to serve.
    struct RouteModel {
        routes: Vec<String>,
        seen: Mutex<Vec<String>>,
    }

    impl ModelClient for RouteModel {
        fn available_routes(&self) -> Vec<String> {
            self.routes.clone()
        }

        fn complete(
            &self,
            _: &[Message],
            _: &[Value],
            config: &AgentConfig,
        ) -> Result<Reply, ModelFailure> {
            self.seen
                .lock()
                .expect("route model poisoned")
                .push(config.model.clone());
            Ok(Reply {
                message: Message::assistant("ack"),
                usage: Usage::default(),
            })
        }
    }

    #[test]
    fn selecting_a_route_changes_the_next_request_and_an_unknown_route_is_refused() {
        let model = Arc::new(RouteModel {
            routes: vec!["fast".into(), "deep".into()],
            seen: Mutex::new(Vec::new()),
        });
        let runtime = AgentRuntime::new(AgentConfig::default(), model.clone(), ToolRegistry::new());
        let mut agent = runtime.new_loop("session", "parent", 0, true);
        let before = agent.config().model.clone();
        assert!(!agent.set_model("missing"), "an unknown route is refused");
        assert_eq!(agent.config().model, before);
        assert!(agent.set_model("deep"));
        let result = agent.run(Some("hi"));
        assert_eq!(result.status, RunStatus::Completed);
        let seen = model.seen.lock().expect("route model poisoned").clone();
        assert_eq!(seen, vec!["deep".to_owned()]);
    }

    #[test]
    fn a_client_without_routes_refuses_every_name() {
        let runtime = runtime_with(Arc::new(RecordingModel::new()), AgentConfig::default());
        let mut agent = runtime.new_loop("session", "parent", 0, true);
        let before = agent.config().model.clone();
        assert!(!agent.set_model("anything"));
        assert_eq!(agent.config().model, before);
    }

    struct SchemaRecordingModel {
        schemas: Mutex<Vec<Vec<Value>>>,
        replies: Mutex<VecDeque<Message>>,
    }

    impl SchemaRecordingModel {
        fn new(replies: impl IntoIterator<Item = Message>) -> Self {
            Self {
                schemas: Mutex::new(Vec::new()),
                replies: Mutex::new(replies.into_iter().collect()),
            }
        }

        fn schemas(&self) -> Vec<Vec<Value>> {
            self.schemas.lock().unwrap().clone()
        }
    }

    impl ModelClient for SchemaRecordingModel {
        fn complete(
            &self,
            _: &[Message],
            schemas: &[Value],
            _: &AgentConfig,
        ) -> Result<Reply, ModelFailure> {
            self.schemas.lock().unwrap().push(schemas.to_vec());
            let message = self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Message::assistant("done"));
            Ok(Reply {
                message,
                usage: Usage::default(),
            })
        }
    }

    /// Records the cache epoch the loop hands to a context-aware adapter.
    struct CacheRecordingModel {
        epochs: Mutex<Vec<Option<u64>>>,
        replies: Mutex<VecDeque<Message>>,
    }

    impl CacheRecordingModel {
        fn new(replies: impl IntoIterator<Item = Message>) -> Self {
            Self {
                epochs: Mutex::new(Vec::new()),
                replies: Mutex::new(replies.into_iter().collect()),
            }
        }

        fn epochs(&self) -> Vec<Option<u64>> {
            self.epochs.lock().unwrap().clone()
        }
    }

    impl ModelClient for CacheRecordingModel {
        fn complete_with_context(
            &self,
            _messages: &[Message],
            _tools: &[Value],
            _config: &AgentConfig,
            context: &crate::model::ModelContext<'_>,
        ) -> Result<crate::model::ModelCompletion, ModelFailure> {
            self.epochs
                .lock()
                .unwrap()
                .push(context.cache.map(|cache| cache.epoch));
            let message = self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Message::assistant("done"));
            Ok(crate::model::ModelCompletion::new(
                Reply {
                    message,
                    usage: Usage::default(),
                },
                0,
            ))
        }

        fn complete(
            &self,
            _messages: &[Message],
            _tools: &[Value],
            _config: &AgentConfig,
        ) -> Result<Reply, ModelFailure> {
            unreachable!("the loop always supplies a context")
        }
    }

    #[test]
    fn cache_epoch_is_stable_across_appends_and_changes_with_the_system_prompt() {
        let model = Arc::new(CacheRecordingModel::new([
            Message::assistant_calls(
                None,
                vec![ToolCall {
                    id: "c1".into(),
                    kind: "function".into(),
                    function: FunctionCall {
                        name: "echo".into(),
                        arguments: "{}".into(),
                    },
                }],
            ),
            Message::assistant("done"),
        ]));
        let config = AgentConfig {
            max_steps: 3,
            ..AgentConfig::default()
        };
        let runtime = AgentRuntime::new(config, model.clone(), ToolRegistry::new());
        let mut agent = runtime.new_loop("cache-session", "cache-agent", 0, true);
        agent.set_system_prompt("stable prefix");
        assert_eq!(agent.run(Some("hello")).status, RunStatus::Completed);

        let epochs = model.epochs();
        assert_eq!(epochs.len(), 2, "one epoch per model step");
        assert_eq!(
            epochs[0], epochs[1],
            "appending the assistant turn and tool result must not invalidate the pin"
        );

        agent.set_system_prompt("changed prefix");
        assert_eq!(agent.run(Some("again")).status, RunStatus::Completed);
        let epochs = model.epochs();
        assert_ne!(
            epochs[2], epochs[0],
            "a replaced system prompt is a new prefix epoch"
        );
    }

    #[test]
    fn interrupt_triggered_by_the_final_reply_runs_before_the_agent_goes_idle() {
        let model = Arc::new(RecordingModel::new());
        let runtime = runtime_with(model.clone(), AgentConfig::default());
        runtime.feedback().register_rule("final-reply", |signal| {
            let FeedbackSignal::ContextLength {
                session_id,
                agent_id,
                ..
            } = signal
            else {
                return Vec::new();
            };
            // "hi" and "ack" each contribute four estimated tokens.
            if signal.crosses_context(8) {
                vec![FeedbackAction::new(
                    FeedbackSpec::new(
                        session_id.clone(),
                        agent_id.clone(),
                        "final-reply",
                        Value::Null,
                    ),
                    FeedbackDelivery::Interrupt,
                )]
            } else {
                Vec::new()
            }
        });

        let mut agent = runtime.new_loop("session", "parent", 0, true);
        let result = agent.run(Some("hi"));
        assert_eq!(result.status, RunStatus::Completed);
        assert_eq!(result.steps, 2);
        let prompt = model.last_prompt();
        assert_eq!(prompt[1].content.as_deref(), Some("ack"));
        assert!(prompt[2]
            .content
            .as_deref()
            .unwrap()
            .contains("final-reply"));
        assert!(runtime
            .inbox()
            .pending_feedback_for("session", "parent")
            .is_empty());
    }

    fn wait_for(mut predicate: impl FnMut() -> bool) -> bool {
        for _ in 0..600 {
            if predicate() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn status(uid: &str, revision: u64) -> TaskStatusUpdate {
        TaskStatusUpdate {
            uid: uid.into(),
            session_id: "session".into(),
            agent_id: "parent".into(),
            state: TaskState::Running,
            revision,
            note: Some(format!("step {revision}")),
            result: String::new(),
            error: None,
        }
    }

    #[test]
    fn loop_injects_pending_linear_progress_into_the_next_step() {
        let model = Arc::new(RecordingModel::new());
        let runtime = runtime_with(model.clone(), AgentConfig::default());
        let record = runtime.tasks().create(
            TaskKind::Background,
            TaskMode::Linear,
            "session",
            "parent",
            "job",
        );
        assert!(runtime.inbox().publish_status(status(&record.uid, 1), 8));
        assert!(runtime.inbox().publish_status(status(&record.uid, 2), 8));

        let mut agent = runtime.new_loop("session", "parent", 0, true);
        assert_eq!(agent.run(Some("go")).status, RunStatus::Completed);

        let contents: Vec<String> = model
            .last_prompt()
            .iter()
            .filter_map(|message| message.content.clone())
            .collect();
        let progress: Vec<&String> = contents
            .iter()
            .filter(|text| text.contains("background task progress"))
            .collect();
        assert_eq!(progress.len(), 2, "both in-flight updates must be injected");
        assert!(progress[0].contains(&format!("uid={}", record.uid)));
        assert!(progress[0].contains("revision=1"));
        assert!(progress[1].contains("revision=2"));
        assert!(!progress[0].contains("step 1"));
        assert!(!progress[1].contains("step 2"));
        assert!(
            contents
                .iter()
                .all(|text| !text.contains("background task finished")),
            "an unfinished task must not look finished"
        );
        assert_eq!(runtime.inbox().pending_status_count(), 0);
        assert_eq!(runtime.inbox().pending_message_count(), 0);
    }

    #[test]
    fn loop_injects_a_minimal_terminal_notice_without_task_output() {
        let model = Arc::new(RecordingModel::new());
        let runtime = runtime_with(model.clone(), AgentConfig::default());
        let record = runtime.tasks().create(
            TaskKind::Background,
            TaskMode::Linear,
            "session",
            "parent",
            "job",
        );
        assert!(runtime.inbox().publish_status(status(&record.uid, 1), 8));
        assert!(runtime
            .tasks()
            .update(&record.uid, |task| task.complete("all steps finished"))
            .is_some());
        let finished = runtime.tasks().get(&record.uid).expect("task record");
        assert!(runtime
            .inbox()
            .publish_terminal(TaskSnapshot::from(&finished)));

        let mut agent = runtime.new_loop("session", "parent", 0, true);
        assert_eq!(agent.run(Some("go")).status, RunStatus::Completed);

        let contents: Vec<String> = model
            .last_prompt()
            .iter()
            .filter_map(|message| message.content.clone())
            .collect();
        assert!(
            contents
                .iter()
                .any(|text| text.contains("background task finished")),
            "the completion message must reach the prompt"
        );
        assert!(
            contents
                .iter()
                .any(|text| text.contains(&format!("task_uid={}", record.uid))),
            "the completion message must carry the opaque task handle"
        );
        assert!(
            contents
                .iter()
                .any(|text| text.contains("status=completed")),
            "the completion message must carry the task state"
        );
        assert!(
            contents
                .iter()
                .all(|text| !text.contains("all steps finished")),
            "task output must be read through the inspect tool"
        );
        assert_eq!(runtime.inbox().pending_status_count(), 0);
        assert_eq!(runtime.inbox().pending_message_count(), 0);
    }

    #[test]
    fn loop_does_not_consume_traffic_addressed_to_other_agents() {
        let model = Arc::new(RecordingModel::new());
        let runtime = runtime_with(model.clone(), AgentConfig::default());
        let record = runtime.tasks().create(
            TaskKind::Background,
            TaskMode::Poll,
            "session",
            "someone-else",
            "job",
        );
        assert!(runtime
            .tasks()
            .update(&record.uid, |task| task.complete("done elsewhere"))
            .is_some());
        let finished = runtime.tasks().get(&record.uid).expect("task record");
        assert!(runtime
            .inbox()
            .publish_terminal(TaskSnapshot::from(&finished)));

        let mut agent = runtime.new_loop("session", "parent", 0, true);
        agent.run(Some("go"));

        assert_eq!(
            runtime.inbox().pending_message_count(),
            1,
            "another agent's mail must stay queued"
        );
        let prompt = model.last_prompt();
        assert!(prompt.iter().all(|message| !message
            .content
            .as_deref()
            .unwrap_or("")
            .contains("finished")));
    }

    #[test]
    fn dispatch_reuses_a_running_task_and_starts_a_new_one_after_completion() {
        let model = Arc::new(RecordingModel::new());
        let runtime = runtime_with(model, AgentConfig::default());
        let spec =
            TaskSpec::new(TaskKind::Background, TaskMode::Poll, "job").with_idempotency_key("key");

        let first = runtime
            .dispatch_task("session", "parent", spec.clone(), |_| Ok("first".into()))
            .expect("dispatch must succeed");
        assert!(!first.reused);
        assert!(
            wait_for(|| runtime
                .tasks()
                .get(&first.uid)
                .is_some_and(|task| task.is_done())),
            "the first dispatch must finish"
        );

        // A finished task must not block a fresh run of the same work.
        let second = runtime
            .dispatch_task("session", "parent", spec, |_| Ok("second".into()))
            .expect("dispatch must succeed");
        assert!(!second.reused);
        assert_ne!(second.uid, first.uid);
        assert_eq!(runtime.tasks().len(), 2);

        let slow = TaskSpec::new(TaskKind::Background, TaskMode::Poll, "slow")
            .with_idempotency_key("slow-key");
        let running = runtime
            .dispatch_task("session", "parent", slow.clone(), |task| {
                wait_for(|| task.is_cancelled());
                Err("cancelled".into())
            })
            .expect("dispatch must succeed");
        let reused = runtime
            .dispatch_task("session", "parent", slow, |_| Ok("must not run".into()))
            .expect("dispatch must succeed");
        assert!(reused.reused, "an unfinished task must be reused");
        assert_eq!(reused.uid, running.uid);

        runtime
            .cancel_task("session", "parent", &running.uid, "test done")
            .expect("cancel must succeed");
    }

    #[test]
    fn dispatch_rejects_and_leaves_no_record_when_the_cap_is_reached() {
        let model = Arc::new(RecordingModel::new());
        let config = AgentConfig {
            max_background_tasks: 1,
            ..AgentConfig::default()
        };
        let runtime = runtime_with(model, config);

        let held = runtime
            .dispatch_task(
                "session",
                "parent",
                TaskSpec::new(TaskKind::Background, TaskMode::Poll, "held"),
                |task| {
                    for _ in 0..400 {
                        if task.is_cancelled() {
                            return Err("cancelled".into());
                        }
                        thread::sleep(Duration::from_millis(5));
                    }
                    Ok("held".into())
                },
            )
            .expect("first dispatch must succeed");

        let rejected = runtime.dispatch_task(
            "session",
            "parent",
            TaskSpec::new(TaskKind::Background, TaskMode::Poll, "extra"),
            |_| Ok("extra".into()),
        );
        assert!(rejected.is_err());
        assert_eq!(
            runtime.tasks().len(),
            1,
            "a rejected dispatch must not leave a ghost record"
        );

        runtime
            .cancel_task("session", "parent", &held.uid, "test done")
            .expect("cancel must succeed");
    }

    #[test]
    fn cancel_task_is_scoped_to_the_owning_session_and_parent() {
        let model = Arc::new(RecordingModel::new());
        let runtime = runtime_with(model, AgentConfig::default());
        let dispatch = runtime
            .dispatch_task(
                "session",
                "parent",
                TaskSpec::new(TaskKind::Background, TaskMode::Poll, "job"),
                |task| {
                    for _ in 0..200 {
                        if task.is_cancelled() {
                            return Err("cancelled".into());
                        }
                        thread::sleep(Duration::from_millis(5));
                    }
                    Ok("done".into())
                },
            )
            .expect("dispatch must succeed");

        assert!(runtime
            .cancel_task("other", "parent", &dispatch.uid, "no")
            .is_err());
        assert!(runtime
            .cancel_task("session", "other-parent", &dispatch.uid, "no")
            .is_err());
        assert!(runtime
            .cancel_task("session", "parent", "missing", "no")
            .is_err());

        runtime
            .cancel_task("session", "parent", &dispatch.uid, "ok")
            .expect("the owning parent may cancel");
        assert_eq!(
            runtime.tasks().get(&dispatch.uid).unwrap().state,
            TaskState::Cancelled
        );
    }

    #[test]
    fn cancelled_task_emits_exactly_one_terminal_message() {
        let model = Arc::new(RecordingModel::new());
        let runtime = runtime_with(model, AgentConfig::default());
        let dispatch = runtime
            .dispatch_task(
                "session",
                "parent",
                TaskSpec::new(TaskKind::Background, TaskMode::Linear, "job"),
                |task| {
                    for _ in 0..200 {
                        if task.is_cancelled() {
                            return Err("cancelled".into());
                        }
                        task.note("working");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Ok("done".into())
                },
            )
            .expect("dispatch must succeed");

        runtime
            .cancel_task("session", "parent", &dispatch.uid, "stop")
            .expect("cancel must succeed");
        runtime
            .cancel_task("session", "parent", &dispatch.uid, "stop again")
            .expect("cancelling twice is a no-op");

        let messages = runtime.inbox().drain_messages_for("session", "parent");
        assert_eq!(messages.len(), 1);
        assert!(messages[0].content.contains("cancelled"));
    }

    /// A foreground sub-agent that answers through the model.
    struct ChildModel {
        calls: Mutex<usize>,
    }

    impl ModelClient for ChildModel {
        fn complete(
            &self,
            _: &[Message],
            _: &[Value],
            _: &AgentConfig,
        ) -> Result<Reply, ModelFailure> {
            let mut calls = self.calls.lock().expect("child model poisoned");
            *calls += 1;
            Ok(Reply {
                message: Message::assistant("child result"),
                usage: Usage::default(),
            })
        }
    }

    fn subagent_tool() -> ToolRegistry {
        let tools = ToolRegistry::new();
        tools.register(crate::tools::SubAgentTool);
        tools
    }

    #[test]
    fn background_subagent_runs_as_a_poll_task_and_reports_once() {
        let model = Arc::new(ChildModel {
            calls: Mutex::new(0),
        });
        let runtime = AgentRuntime::new(AgentConfig::default(), model, subagent_tool());
        let context = ToolContext {
            session_id: "session".into(),
            agent_id: "parent".into(),
            depth: 0,
            foreground: true,
            config: runtime.config().clone(),
            tasks: runtime.tasks().clone(),
            inbox: runtime.inbox().clone(),
            runtime: runtime.clone(),
            cancellation: CancellationToken::default(),
        };

        let uid = runtime
            .spawn_subagent(&context, "do it".into(), "helper".into())
            .expect("sub-agent dispatch must succeed");
        for _ in 0..400 {
            if runtime.tasks().get(&uid).is_some_and(|task| task.is_done()) {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            wait_for(|| runtime.inbox().pending_message_count() > 0),
            "the sub-agent result must be queued"
        );
        let task = runtime.tasks().get(&uid).expect("task record");
        assert_eq!(task.kind, TaskKind::SubAgent);
        assert_eq!(task.mode, TaskMode::Poll);
        assert_eq!(task.state, TaskState::Completed);
        assert_eq!(task.result, "child result");
        assert_eq!(
            runtime
                .inbox()
                .drain_messages_for("session", "parent")
                .len(),
            1
        );
        assert_eq!(runtime.inbox().pending_message_count(), 0);
    }

    #[test]
    fn subagent_respects_the_depth_limit() {
        let model = Arc::new(ChildModel {
            calls: Mutex::new(0),
        });
        let config = AgentConfig {
            max_agent_depth: 1,
            ..AgentConfig::default()
        };
        let runtime = AgentRuntime::new(config, model, subagent_tool());
        let context = ToolContext {
            session_id: "session".into(),
            agent_id: "parent".into(),
            depth: 1,
            foreground: true,
            config: runtime.config().clone(),
            tasks: runtime.tasks().clone(),
            inbox: runtime.inbox().clone(),
            runtime: runtime.clone(),
            cancellation: CancellationToken::default(),
        };
        let rejected = runtime
            .spawn_subagent(&context, "do it".into(), "helper".into())
            .expect_err("depth 1 with max_agent_depth 1 has no room for a child");
        assert!(rejected.contains("maximum agent depth"), "{rejected}");
        assert!(
            runtime.tasks().is_empty(),
            "a rejected depth must not leave a task record behind"
        );
        assert!(
            runtime
                .query_subagents("session", "parent", None)
                .expect("query")
                .is_empty(),
            "a rejected depth must not leave a sub-agent record behind"
        );
    }

    #[test]
    fn nested_dispatch_below_the_depth_limit_is_allowed() {
        let model = Arc::new(ChildModel {
            calls: Mutex::new(0),
        });
        let config = AgentConfig {
            max_agent_depth: 3,
            ..AgentConfig::default()
        };
        let runtime = AgentRuntime::new(config, model, subagent_tool());
        let _root = runtime.new_loop("session", "root", 0, true);
        let _child = runtime.new_loop("session", "child", 1, true);
        let context = runtime
            .subagent_context("session", "child")
            .expect("registered");
        assert_eq!(
            context.depth, 1,
            "the caller is one level below the max_agent_depth 3 ceiling"
        );

        let nested = runtime
            .dispatch_subagent(
                &context,
                crate::subagent::DispatchRequest {
                    task: "nested work".into(),
                    background: false,
                    ..Default::default()
                },
            )
            .expect("a child at depth 1 may still delegate");
        assert_eq!(nested.status, crate::subagent::SubAgentStatus::Completed);
        assert_eq!(
            nested.parent_uid, "child",
            "the nested conversation is owned by the delegating child"
        );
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

    fn find_description<'a>(schemas: &'a [Value], tool_name: &str) -> &'a str {
        schemas
            .iter()
            .find(|schema| schema["function"]["name"].as_str() == Some(tool_name))
            .and_then(|schema| schema["function"]["description"].as_str())
            .expect("schema description")
    }

    #[test]
    fn optimization_schemas_keep_a_stable_prefix_until_history_is_compacted() {
        let schemas_model = Arc::new(SchemaRecordingModel::new([
            Message::assistant("first answer"),
            Message::assistant("second answer"),
        ]));
        let config = AgentConfig {
            self_optimization: true,
            ..AgentConfig::default()
        };
        let tools = ToolRegistry::new();
        tools.register(crate::tools::EchoTool);
        let runtime = AgentRuntime::new(config, schemas_model.clone(), tools);
        let mut agent = runtime.new_loop("session", "parent", 0, true);
        agent.set_system_prompt("stable system prefix");

        assert_eq!(
            agent.run(Some("first request")).status,
            RunStatus::Completed
        );
        assert_eq!(
            agent.run(Some("second request")).status,
            RunStatus::Completed
        );
        let schemas = schemas_model.schemas();
        assert_eq!(schemas.len(), 2);
        assert_eq!(schemas[0], schemas[1]);
        assert!(find_description(&schemas[0], "echo").contains("Return the provided text"));
        assert!(!find_description(&schemas[0], "echo").contains("Measured call cost"));
        assert!(schemas[0]
            .iter()
            .any(|schema| schema["function"]["name"] == "review_tool_cost"));
    }

    #[test]
    fn compaction_refreshes_tool_schema_only_after_discarding_history() {
        let model = Arc::new(SchemaRecordingModel::new([
            Message::assistant_calls(
                None,
                vec![tool_call(
                    "call-1",
                    "echo",
                    serde_json::json!({"text":"done"}),
                )],
            ),
            Message::assistant_calls(
                None,
                vec![tool_call(
                    "review-1",
                    "review_tool_cost",
                    serde_json::json!({"call_id":"call-1", "estimated_cost":5}),
                )],
            ),
            Message::assistant("finished"),
        ]));
        let config = AgentConfig {
            self_optimization: true,
            keep_recent_messages: 1,
            context_token_limit: 25,
            ..AgentConfig::default()
        };
        let tools = ToolRegistry::new();
        tools.register(crate::tools::EchoTool);
        let runtime = AgentRuntime::new(config, model.clone(), tools);
        let mut agent = runtime.new_loop("session", "parent", 0, true);
        agent.set_system_prompt("system");
        agent.run(Some("x"));

        let schemas = model.schemas();
        assert_eq!(schemas.len(), 3);
        assert_eq!(schemas[0], schemas[1]);
        assert!(!find_description(&schemas[0], "echo").contains("Measured call cost"));
        assert!(!find_description(&schemas[1], "echo").contains("Measured call cost"));
        assert!(find_description(&schemas[2], "echo").contains("Measured call cost 100"));
        assert!(find_description(&schemas[2], "echo").contains("Model estimate 5/8"));
        assert_ne!(schemas[1], schemas[2]);

        let memory_at = agent
            .messages()
            .iter()
            .position(crate::optimization::is_memory)
            .expect("automatic compaction must persist optimization memory");
        assert!(memory_at > 0);
        assert_eq!(agent.messages()[memory_at - 1].role, Role::System);
    }

    /// A model that reports provider usage, answers with a tool call while asked to,
    /// and serves the compaction summary on the tool-free request.
    struct CompactingModel {
        prompts: Mutex<Vec<Vec<Message>>>,
        steps: Mutex<usize>,
        prompt_tokens: usize,
        threshold_replies: usize,
    }

    impl CompactingModel {
        fn new(prompt_tokens: usize, threshold_replies: usize) -> Self {
            Self {
                prompts: Mutex::new(Vec::new()),
                steps: Mutex::new(0),
                prompt_tokens,
                threshold_replies,
            }
        }

        fn prompts(&self) -> Vec<Vec<Message>> {
            self.prompts.lock().unwrap().clone()
        }
    }

    impl ModelClient for CompactingModel {
        fn complete(
            &self,
            messages: &[Message],
            tools: &[Value],
            _: &AgentConfig,
        ) -> Result<Reply, ModelFailure> {
            self.prompts.lock().unwrap().push(messages.to_vec());
            // A tool-free request is the compaction summary.
            if tools.is_empty() {
                return Ok(Reply {
                    message: Message::assistant("SUMMARY-OF-EARLIER-TURNS"),
                    usage: Usage::default(),
                });
            }
            let mut steps = self.steps.lock().unwrap();
            *steps += 1;
            let step = *steps;
            let message = if step <= self.threshold_replies {
                Message::assistant_calls(
                    Some(format!("step {step}")),
                    vec![tool_call(
                        &format!("call-{step}"),
                        "echo",
                        serde_json::json!({"text": "payload"}),
                    )],
                )
            } else {
                Message::assistant("finished")
            };
            Ok(Reply {
                message,
                usage: Usage {
                    prompt_tokens: self.prompt_tokens,
                    completion_tokens: 1,
                    ..Usage::default()
                },
            })
        }
    }

    fn compaction_config(threshold: usize, retain: RetainRule) -> AgentConfig {
        let mut config = AgentConfig {
            max_steps: 8,
            tool_timeout_millis: 0,
            ..AgentConfig::default()
        };
        config.compaction = crate::compaction::CompactionConfig {
            threshold_tokens: threshold,
            retain,
            ..crate::compaction::CompactionConfig::default()
        };
        config
    }

    #[test]
    fn a_reply_over_its_threshold_compacts_after_the_tool_batch_and_the_run_continues() {
        let model = Arc::new(CompactingModel::new(5_000, 2));
        let tools = ToolRegistry::new();
        tools.register(crate::tools::EchoTool);
        let runtime = AgentRuntime::new(
            compaction_config(1_000, RetainRule::Messages { count: 1 }),
            model.clone(),
            tools,
        );
        let mut agent = runtime.new_loop("session", "parent", 0, true);
        agent.set_system_prompt("system prompt");

        let result = agent.run(Some("do the work"));

        assert_eq!(result.status, RunStatus::Completed);
        // Two replies carried tool calls and both crossed the threshold, so both were
        // followed by a pass.
        assert_eq!(result.compactions.len(), 2, "one pass per crossing reply");
        let first = &result.compactions[0];
        assert_eq!(first.prompt_tokens, 5_000);
        assert_eq!(first.threshold_tokens, 1_000);
        assert_eq!(first.retain, RetainRule::Messages { count: 1 });
        assert_eq!(
            first.summarized_messages, 1,
            "only the user turn was replaced"
        );
        assert!(first.summary_tokens > 0);

        // The second pass folds the previous summary in instead of stacking summaries:
        // the region is the installed prefix plus the messages the first pass kept.
        let second = &result.compactions[1];
        assert_eq!(second.summarized_messages, 3);
        assert_eq!(second.retained_messages, 2);

        // The local transcript keeps every message it ever committed.
        assert!(result
            .messages
            .iter()
            .any(|message| message.tool_call_id.as_deref() == Some("call-1")));

        // The outgoing view carries the summary and only the retained tail, so the
        // region the first pass replaced is never sent again.
        let prompts = model.prompts();
        let last = prompts.last().expect("a final request");
        assert_eq!(last[0].text(), "system prompt");
        assert_eq!(
            last[1].name.as_deref(),
            Some(crate::compaction::COMPACTION_SUMMARY_NAME)
        );
        assert!(
            !last.iter().any(|message| message.text() == "do the work"),
            "the compacted user turn must not be sent again"
        );
        assert!(
            !last
                .iter()
                .any(|message| message.tool_call_id.as_deref() == Some("call-1")),
            "the first tool exchange was summarized away"
        );
        assert!(last
            .iter()
            .any(|message| message.tool_call_id.as_deref() == Some("call-2")));
        // Exactly one summary message is in the view, never a chain of them.
        assert_eq!(
            last.iter()
                .filter(|message| message.name.as_deref()
                    == Some(crate::compaction::COMPACTION_SUMMARY_NAME))
                .count(),
            1
        );
        assert!(agent.compaction().is_some());
        assert_eq!(runtime.outbox_snapshot().compaction_running, 0);
        assert_eq!(runtime.outbox_snapshot().compaction_queued, 0);
    }

    #[test]
    fn a_reply_under_its_threshold_never_compacts() {
        let model = Arc::new(CompactingModel::new(10, 1));
        let tools = ToolRegistry::new();
        tools.register(crate::tools::EchoTool);
        let runtime = AgentRuntime::new(
            compaction_config(1_000, RetainRule::Messages { count: 2 }),
            model.clone(),
            tools,
        );
        let mut agent = runtime.new_loop("session", "parent", 0, true);
        agent.set_system_prompt("system prompt");

        let result = agent.run(Some("do the work"));

        assert_eq!(result.status, RunStatus::Completed);
        assert!(result.compactions.is_empty());
        assert!(model.prompts().iter().all(|prompt| prompt
            .iter()
            .all(|message| !message.text().contains("SUMMARY-OF-EARLIER-TURNS"))));
    }

    #[test]
    fn a_reply_without_tool_calls_never_compacts_even_over_the_threshold() {
        let model = Arc::new(CompactingModel::new(9_000, 0));
        let tools = ToolRegistry::new();
        tools.register(crate::tools::EchoTool);
        let runtime = AgentRuntime::new(
            compaction_config(1_000, RetainRule::Messages { count: 2 }),
            model.clone(),
            tools,
        );
        let mut agent = runtime.new_loop("session", "parent", 0, true);

        let result = agent.run(Some("just answer"));

        assert_eq!(result.status, RunStatus::Completed);
        assert!(result.compactions.is_empty());
        assert_eq!(model.prompts().len(), 1, "no summary request was sent");
    }

    #[test]
    fn a_failed_summary_leaves_the_transcript_and_the_run_intact() {
        struct RefusingSummary {
            steps: Mutex<usize>,
        }
        impl ModelClient for RefusingSummary {
            fn complete(
                &self,
                _: &[Message],
                tools: &[Value],
                _: &AgentConfig,
            ) -> Result<Reply, ModelFailure> {
                if tools.is_empty() {
                    return Err(ModelFailure::new(
                        ModelFailureKind::RateLimit,
                        "provider detail must stay out of the run result",
                    ));
                }
                let mut steps = self.steps.lock().unwrap();
                *steps += 1;
                Ok(Reply {
                    message: if *steps == 1 {
                        Message::assistant_calls(
                            None,
                            vec![tool_call(
                                "call-1",
                                "echo",
                                serde_json::json!({"text": "x"}),
                            )],
                        )
                    } else {
                        Message::assistant("continued anyway")
                    },
                    usage: Usage {
                        prompt_tokens: 5_000,
                        completion_tokens: 1,
                        ..Usage::default()
                    },
                })
            }
        }
        let model = Arc::new(RefusingSummary {
            steps: Mutex::new(0),
        });
        let tools = ToolRegistry::new();
        tools.register(crate::tools::EchoTool);
        let runtime = AgentRuntime::new(
            compaction_config(1_000, RetainRule::Messages { count: 1 }),
            model,
            tools,
        );
        let mut agent = runtime.new_loop("session", "parent", 0, true);

        let result = agent.run(Some("work"));

        assert_eq!(result.status, RunStatus::Completed);
        assert_eq!(result.output, "continued anyway");
        assert!(result.compactions.is_empty());
        assert!(agent.compaction().is_none());
        assert!(result
            .messages
            .iter()
            .any(|message| message.tool_call_id.as_deref() == Some("call-1")));
    }

    #[test]
    fn compaction_is_queued_behind_the_tool_batch_it_was_decided_in() {
        /// Records when the summary request starts relative to the tool body.
        struct TraceModel {
            log: Arc<Mutex<Vec<&'static str>>>,
            steps: Mutex<usize>,
        }
        struct SlowEcho(Arc<Mutex<Vec<&'static str>>>);
        impl crate::tool::Tool for SlowEcho {
            fn schema(&self) -> crate::tool::ToolSchema {
                crate::tool::ToolSchema {
                    name: "slow".into(),
                    description: "Record that its body ran".into(),
                    parameters: serde_json::json!({"type": "object", "properties": {}}),
                }
            }
            fn execute(
                &self,
                _: &crate::tool::ToolContext,
                call: &crate::model::ToolCall,
            ) -> Result<crate::tool::ToolResult, String> {
                self.0.lock().unwrap().push("tool");
                Ok(crate::tool::ToolResult::ok(call, "ok"))
            }
        }
        impl ModelClient for TraceModel {
            fn complete(
                &self,
                _: &[Message],
                tools: &[Value],
                _: &AgentConfig,
            ) -> Result<Reply, ModelFailure> {
                if tools.is_empty() {
                    self.log.lock().unwrap().push("compaction");
                    return Ok(Reply {
                        message: Message::assistant("summary"),
                        usage: Usage::default(),
                    });
                }
                let mut steps = self.steps.lock().unwrap();
                *steps += 1;
                Ok(Reply {
                    message: if *steps == 1 {
                        Message::assistant_calls(
                            None,
                            vec![tool_call("call-1", "slow", serde_json::json!({}))],
                        )
                    } else {
                        Message::assistant("done")
                    },
                    usage: Usage {
                        prompt_tokens: 5_000,
                        completion_tokens: 1,
                        ..Usage::default()
                    },
                })
            }
        }
        let log = Arc::new(Mutex::new(Vec::new()));
        let tools = ToolRegistry::new();
        tools.register(SlowEcho(log.clone()));
        let runtime = AgentRuntime::new(
            compaction_config(1_000, RetainRule::Messages { count: 1 }),
            Arc::new(TraceModel {
                log: log.clone(),
                steps: Mutex::new(0),
            }),
            tools,
        );
        let mut agent = runtime.new_loop("session", "parent", 0, true);

        assert_eq!(agent.run(Some("work")).status, RunStatus::Completed);

        assert_eq!(
            log.lock().unwrap().as_slice(),
            ["tool", "compaction"],
            "compaction must run after the tool body, never before it"
        );
    }

    #[test]
    fn a_run_that_stops_at_its_step_limit_leaves_the_compaction_lane_clean() {
        let model = Arc::new(CompactingModel::new(5_000, 3));
        let tools = ToolRegistry::new();
        tools.register(crate::tools::EchoTool);
        let mut config = compaction_config(1_000, RetainRule::Messages { count: 1 });
        config.max_steps = 1;
        let runtime = AgentRuntime::new(config, model, tools);
        let mut agent = runtime.new_loop("session", "parent", 0, true);

        let result = agent.run(Some("work"));

        assert_eq!(result.status, RunStatus::MaxSteps);
        // The step budget bounds model steps, not the summarization a finished batch
        // already committed to, so the pass still runs before the loop exits.
        assert_eq!(result.compactions.len(), 1);
        let snapshot = runtime.outbox_snapshot();
        assert_eq!(
            snapshot.compaction_queued, 0,
            "no reservation may be stranded"
        );
        assert_eq!(snapshot.compaction_running, 0);
        assert_eq!(snapshot.stats.cancelled, 0);
    }

    #[test]
    fn replacing_the_system_prompt_drops_the_installed_prefix() {
        let model = Arc::new(CompactingModel::new(5_000, 1));
        let tools = ToolRegistry::new();
        tools.register(crate::tools::EchoTool);
        let runtime = AgentRuntime::new(
            compaction_config(1_000, RetainRule::Messages { count: 1 }),
            model,
            tools,
        );
        let mut agent = runtime.new_loop("session", "parent", 0, true);
        agent.set_system_prompt("first");
        assert_eq!(agent.run(Some("work")).status, RunStatus::Completed);
        assert!(agent.compaction().is_some());

        agent.set_system_prompt("second");

        assert!(agent.compaction().is_none());
        assert!(agent.prefix_messages().is_empty());
        assert_eq!(agent.retained_start(), 1);
    }

    #[test]
    fn goal_tracking_records_shortcuts_and_omitted_calls() {
        use crate::optimization::{Checkpoint, GoalState};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let model = Arc::new(SchemaRecordingModel::new([
            Message::assistant_calls(
                None,
                vec![tool_call(
                    "call-1",
                    "echo",
                    serde_json::json!({"text":"one"}),
                )],
            ),
            Message::assistant_calls(
                None,
                vec![tool_call(
                    "call-2",
                    "echo",
                    serde_json::json!({"text":"two"}),
                )],
            ),
            Message::assistant_calls(
                None,
                vec![tool_call(
                    "call-3",
                    "echo",
                    serde_json::json!({"text":"three"}),
                )],
            ),
            Message::assistant("goal reached"),
        ]));
        let config = AgentConfig {
            self_optimization: true,
            max_steps: 4,
            ..AgentConfig::default()
        };
        let tools = ToolRegistry::new();
        tools.register(crate::tools::EchoTool);
        let runtime = AgentRuntime::new(config, model, tools);
        let mut agent = runtime.new_loop("session", "parent", 0, true);
        let states = Arc::new(AtomicUsize::new(0));
        let probe_states = states.clone();
        assert!(agent.track_goal(move || {
            let index = probe_states.fetch_add(1, Ordering::SeqCst);
            match index {
                0 => GoalState::Pending(Some(Checkpoint {
                    environment_revision: 1,
                    state: [1; 32],
                })),
                1 => GoalState::Pending(Some(Checkpoint {
                    environment_revision: 1,
                    state: [2; 32],
                })),
                2 => GoalState::Pending(Some(Checkpoint {
                    environment_revision: 1,
                    state: [2; 32],
                })),
                3 => GoalState::Pending(Some(Checkpoint {
                    environment_revision: 1,
                    state: [1; 32],
                })),
                4 => GoalState::Pending(Some(Checkpoint {
                    environment_revision: 1,
                    state: [1; 32],
                })),
                _ => GoalState::Reached,
            }
        }));

        assert_eq!(agent.run(Some("goal")).status, RunStatus::Completed);
        let report = agent.goal_report().expect("goal was verified");
        assert_eq!(report.executed_calls, 3);
        assert_eq!(report.shortest_observed_calls, Some(1));
        assert_eq!(
            report.omitted_call_ids,
            vec!["call-1".to_owned(), "call-2".to_owned()]
        );
        assert!(report.reached_after_tool_batch);
    }
}

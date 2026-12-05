use crate::config::AgentConfig;
use crate::context_compactor::ContextCompactor;
use crate::feedback::{Feedback, FeedbackEvent};
use crate::inbox::{Inbox, TaskSnapshot, TaskStatusUpdate};
use crate::model::{
    Message, ModelClient, ModelContext, ModelFailure, ModelFailureKind, Role, Usage,
};
use crate::network::{NetworkClient, NetworkError, StrictSecurityMode};
use crate::task::{TaskKind, TaskMode, TaskState, TaskStore};
use crate::tool::{ApprovalHandler, AutoApprove, CancellationToken, ToolContext, ToolRegistry};
use crate::tool_loop::ToolLoop;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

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
}

impl TaskSpec {
    pub fn new(kind: TaskKind, mode: TaskMode, label: impl Into<String>) -> Self {
        Self {
            kind,
            mode,
            label: label.into(),
            idempotency_key: String::new(),
        }
    }

    pub fn with_idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = key.into();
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
    child_seq: AtomicU64,
    active_background: Arc<AtomicUsize>,
    active_subagents: Arc<AtomicUsize>,
    subagent_slots: Mutex<()>,
    task_slots: Mutex<()>,
    task_cancellations: Arc<Mutex<HashMap<String, CancellationToken>>>,
    background_pool: threadpool::ThreadPool,
    tool_pool: threadpool::ThreadPool,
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
        let background_workers = config.background_worker_threads.max(1);
        let tool_workers = config.max_tool_parallelism.max(1);
        Self {
            inner: Arc::new(RuntimeInner {
                security: StrictSecurityMode::new(config.network.strict_security),
                network: OnceLock::new(),
                config,
                model,
                tools,
                tasks,
                inbox,
                feedback: Feedback::new(),
                approval,
                child_seq: AtomicU64::new(1),
                active_background: Arc::new(AtomicUsize::new(0)),
                active_subagents: Arc::new(AtomicUsize::new(0)),
                subagent_slots: Mutex::new(()),
                task_slots: Mutex::new(()),
                task_cancellations: Arc::new(Mutex::new(HashMap::new())),
                background_pool: threadpool::ThreadPool::new(background_workers),
                tool_pool: threadpool::ThreadPool::new(tool_workers),
            }),
        }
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

    pub fn authorize(
        &self,
        context: &ToolContext,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> bool {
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
        } = spec;

        // Serialize admission so concurrent loops cannot exceed the cap and two identical
        // keys racing in cannot both start work.
        let _slots = self
            .inner
            .task_slots
            .lock()
            .map_err(|_| "task admission lock poisoned")?;
        let _subagent_slots = if kind == TaskKind::SubAgent {
            Some(
                self.inner
                    .subagent_slots
                    .lock()
                    .map_err(|_| "sub-agent admission lock poisoned")?,
            )
        } else {
            None
        };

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
        if kind == TaskKind::SubAgent
            && self.inner.active_subagents.load(Ordering::Acquire)
                >= self.inner.config.max_subagent_parallelism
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
        let uid = record.uid.clone();

        let cancellation = CancellationToken::default();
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
        pool.execute(move || {
            let _permit = ActiveTaskPermit {
                background: active_background,
                subagents: (kind == TaskKind::SubAgent).then_some(active_subagents),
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
            if let Ok(mut tokens) = cancellation_map.lock() {
                tokens.remove(&worker_uid);
            }
        });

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
        if let Some(token) = self
            .inner
            .task_cancellations
            .lock()
            .map_err(|_| "task cancellation lock poisoned")?
            .get(uid)
        {
            token.cancel();
        }
        let _ = self.inner.tasks.update(uid, |task| {
            if !task.is_done() {
                task.cancel(reason);
            }
        });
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

    /// Spawn a sub-agent as a background poll task.
    ///
    /// Sub-agents keep the poll shape: the parent pulls progress through `query_task`
    /// instead of receiving every step, and only the final answer is queued.
    pub fn spawn_subagent(
        &self,
        context: &ToolContext,
        prompt: String,
        name: String,
    ) -> Result<String, String> {
        if context.depth + 1 >= self.inner.config.max_agent_depth {
            return Err(format!(
                "maximum agent depth {} reached",
                self.inner.config.max_agent_depth
            ));
        }
        let child_id = format!(
            "sub-{}",
            self.inner.child_seq.fetch_add(1, Ordering::Relaxed)
        );
        let runtime = self.clone();
        let child_depth = context.depth + 1;
        self.spawn_task(
            context.session_id.clone(),
            context.agent_id.clone(),
            TaskSpec::new(TaskKind::SubAgent, TaskMode::Poll, name),
            move |task| {
                let timeout = Duration::from_millis(runtime.inner.config.subagent_timeout_millis);
                let cancellation = task.cancellation_token().with_timeout(timeout);
                let mut child = runtime.new_loop_with_cancellation(
                    task.session_id().to_owned(),
                    child_id,
                    child_depth,
                    false,
                    cancellation,
                );
                child.set_system_prompt(
                    "You are a delegated sub-agent. Complete only the assigned task.",
                );
                let result = child.run(Some(&prompt));
                match result.status {
                    RunStatus::Completed => Ok(result.output),
                    RunStatus::MaxSteps => {
                        Err("sub-agent reached the maximum number of steps".into())
                    }
                    _ => Err(result
                        .error
                        .unwrap_or_else(|| format!("sub-agent ended with {:?}", result.status))),
                }
            },
        )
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
            self.inbox.publish_terminal(snapshot);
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
}

type DeltaSink<'a> = dyn FnMut(&str) -> std::io::Result<()> + 'a;

pub struct AgentLoop {
    runtime: AgentRuntime,
    session_id: String,
    agent_id: String,
    depth: usize,
    foreground: bool,
    messages: Vec<Message>,
    cancellation: CancellationToken,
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
        Self {
            runtime,
            session_id,
            agent_id,
            depth,
            foreground,
            messages: Vec::new(),
            cancellation,
        }
    }

    pub fn set_system_prompt(&mut self, prompt: impl Into<String>) {
        self.messages.retain(|message| message.role != Role::System);
        self.messages.insert(0, Message::system(prompt));
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn agent_id(&self) -> &str {
        &self.agent_id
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

    pub fn run(&mut self, user_input: Option<&str>) -> RunResult {
        self.run_inner(user_input, None)
    }

    /// Deliver foreground model text as it becomes available. The assistant
    /// message and tool calls are committed only after the model turn succeeds.
    pub fn run_with_deltas(
        &mut self,
        user_input: Option<&str>,
        on_delta: &mut dyn FnMut(&str) -> std::io::Result<()>,
    ) -> RunResult {
        let on_delta = self.foreground.then_some(on_delta);
        self.run_inner(user_input, on_delta)
    }

    fn run_inner(
        &mut self,
        user_input: Option<&str>,
        mut on_delta: Option<&mut DeltaSink<'_>>,
    ) -> RunResult {
        if let Some(input) = user_input.filter(|text| !text.is_empty()) {
            self.messages.push(Message::user(input));
        }
        let mut total_usage = Usage::default();
        let mut retries_total = 0;
        let mut last_text = String::new();
        for step in 1..=self.runtime.inner.config.max_steps {
            if self.is_aborted() {
                return self.result(
                    RunStatus::Aborted,
                    String::new(),
                    Some("aborted".into()),
                    step - 1,
                    retries_total,
                    total_usage,
                );
            }
            self.collect_task_traffic();
            self.messages.extend(
                self.runtime
                    .feedback()
                    .drain_for(&self.session_id, &self.agent_id)
                    .into_iter()
                    .map(FeedbackEvent::into_message),
            );
            let reply = match self.call_model(&mut retries_total, &mut on_delta) {
                Ok(reply) => reply,
                Err(_) if self.is_aborted() => {
                    let reason = if self.cancellation.is_timed_out() {
                        "timed out"
                    } else {
                        "aborted"
                    };
                    return self.result(
                        RunStatus::Aborted,
                        String::new(),
                        Some(reason.into()),
                        step - 1,
                        retries_total,
                        total_usage,
                    );
                }
                Err(error) => {
                    return self.result(
                        RunStatus::Error,
                        String::new(),
                        Some(error.detail),
                        step,
                        retries_total,
                        total_usage,
                    );
                }
            };
            if self.is_aborted() {
                let reason = if self.cancellation.is_timed_out() {
                    "timed out"
                } else {
                    "aborted"
                };
                return self.result(
                    RunStatus::Aborted,
                    String::new(),
                    Some(reason.into()),
                    step - 1,
                    retries_total,
                    total_usage,
                );
            }
            total_usage = total_usage.plus(reply.usage);
            let assistant = reply.message;
            last_text = assistant.content.clone().unwrap_or_default();
            let calls = assistant.tool_calls.clone();
            self.messages.push(assistant);
            if calls.is_empty() {
                return self.result(
                    RunStatus::Completed,
                    last_text,
                    None,
                    step,
                    retries_total,
                    total_usage,
                );
            }
            let context = ToolContext {
                session_id: self.session_id.clone(),
                agent_id: self.agent_id.clone(),
                depth: self.depth,
                foreground: self.foreground,
                config: self.runtime.inner.config.clone(),
                tasks: self.runtime.inner.tasks.clone(),
                inbox: self.runtime.inner.inbox.clone(),
                runtime: self.runtime.clone(),
                cancellation: self.cancellation.child(),
            };
            let results = ToolLoop::execute_batch(&context, &calls);
            for result in results {
                let content = result.render();
                self.messages
                    .push(Message::tool(result.call_id, result.name, content));
            }
            let has_active_foreground =
                self.runtime.active_background_count() > 0 && self.foreground;
            if ContextCompactor::estimate_tokens(&self.messages)
                > self.runtime.inner.config.context_token_limit
                && !has_active_foreground
            {
                self.messages =
                    ContextCompactor::compact(&self.messages, &self.runtime.inner.config);
            }
        }
        self.result(
            RunStatus::MaxSteps,
            last_text,
            None,
            self.runtime.inner.config.max_steps,
            retries_total,
            total_usage,
        )
    }

    /// Pull everything the inbox holds for this agent at a step boundary.
    ///
    /// Linear progress arrives as an ordered status feed and is injected ahead of
    /// ordinary messages, so the model sees movement before it sees completion.
    fn collect_task_traffic(&mut self) {
        for update in self
            .runtime
            .inner
            .inbox
            .drain_status_for(&self.session_id, &self.agent_id)
        {
            self.messages
                .push(Message::system(render_status_update(&update)));
        }
        for item in self
            .runtime
            .inner
            .inbox
            .drain_messages_for(&self.session_id, &self.agent_id)
        {
            self.messages.push(Message::system(item.content));
        }
    }

    fn call_model(
        &mut self,
        retries_total: &mut usize,
        on_delta: &mut Option<&mut DeltaSink<'_>>,
    ) -> Result<crate::model::Reply, ModelFailure> {
        let schemas = self.runtime.inner.tools.wire_schemas();
        let mut attempts = 0;
        let mut compacted_overflow = false;
        loop {
            if self.is_aborted() {
                return Err(ModelFailure::new(ModelFailureKind::Fatal, "aborted"));
            }
            let network = if self.runtime.inner.model.manages_network_retries() {
                Some(self.runtime.network().map_err(|error| {
                    ModelFailure::new(ModelFailureKind::Fatal, error.to_string())
                })?)
            } else {
                None
            };
            let model = &self.runtime.inner.model;
            let config = &self.runtime.inner.config;
            let context = ModelContext {
                network,
                cancellation: &self.cancellation,
            };
            let mut emitted_text = false;
            let outcome = if let Some(sink) = on_delta.as_deref_mut() {
                model.complete_with_deltas(
                    &self.messages,
                    &schemas,
                    config,
                    &context,
                    &mut |delta| {
                        emitted_text |= !delta.is_empty();
                        sink(delta)
                    },
                )
            } else {
                model.complete_with_context(&self.messages, &schemas, config, &context)
            };
            if let Err(error) = &outcome {
                *retries_total = retries_total.saturating_add(error.retries);
            }
            match outcome {
                Ok(completion) => {
                    *retries_total = retries_total.saturating_add(completion.retries);
                    return Ok(completion.reply);
                }
                Err(error)
                    if error.kind == ModelFailureKind::ContextOverflow
                        && !compacted_overflow
                        && !emitted_text =>
                {
                    compacted_overflow = true;
                    self.messages =
                        ContextCompactor::compact(&self.messages, &self.runtime.inner.config);
                }
                Err(error)
                    if error.kind != ModelFailureKind::Fatal
                        && !emitted_text
                        && !self.runtime.inner.model.manages_network_retries()
                        && attempts < self.runtime.inner.config.max_retries =>
                {
                    attempts += 1;
                    *retries_total += 1;
                    let delay = self
                        .runtime
                        .inner
                        .config
                        .retry_backoff_millis
                        .saturating_mul(1_u64 << attempts.min(4));
                    let until = Instant::now().checked_add(Duration::from_millis(delay));
                    while let Some(remaining) =
                        until.map(|at| at.saturating_duration_since(Instant::now()))
                    {
                        if remaining.is_zero() {
                            break;
                        }
                        if self.is_aborted() {
                            return Err(ModelFailure::new(ModelFailureKind::Fatal, "aborted"));
                        }
                        thread::sleep(remaining.min(Duration::from_millis(20)));
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn result(
        &self,
        status: RunStatus,
        output: String,
        error: Option<String>,
        steps: usize,
        retries: usize,
        usage: Usage,
    ) -> RunResult {
        RunResult {
            status,
            session_id: self.session_id.clone(),
            agent_id: self.agent_id.clone(),
            output,
            error,
            steps,
            retries,
            usage,
            messages: self.messages.clone(),
        }
    }
}

/// Render an in-flight linear update as a system message.
///
/// It is explicitly labelled as progress so the model cannot mistake it for a finished
/// task result.
fn render_status_update(update: &TaskStatusUpdate) -> String {
    let mut text = format!(
        "[background task progress] uid={} agent={} status={} revision={}",
        update.uid,
        update.agent_id,
        update.state.as_str(),
        update.revision
    );
    if let Some(note) = update.note.as_deref() {
        text.push_str(&format!("\nprogress: {note}"));
    }
    if let Some(error) = update.error.as_deref() {
        text.push_str(&format!("\nerror: {error}"));
    } else if !update.result.is_empty() {
        text.push_str(&format!("\nlatest: {}", update.result));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Reply;
    use crate::tool::ToolRegistry;
    use serde_json::Value;
    use std::sync::Mutex;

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
        assert!(progress[0].contains("step 1"));
        assert!(progress[1].contains("step 2"));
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
    fn loop_injects_a_terminal_result_as_an_ordinary_message() {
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
                .any(|text| text.contains("all steps finished")),
            "the completion message must carry the result"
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
        assert!(runtime
            .spawn_subagent(&context, "do it".into(), "helper".into())
            .is_err());
    }
}

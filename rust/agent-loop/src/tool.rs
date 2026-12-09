use crate::config::AgentConfig;
use crate::inbox::Inbox;
use crate::model::ToolCall;
use crate::outbox::OutboxPolicy;
use crate::task::{TaskKind, TaskMode, TaskStore};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// Cooperative cancellation for long-running tool implementations.
///
/// A child token is cancelled when its parent is cancelled, so aborting a loop also
/// stops the tools it started. Deadlines propagate the same way.
#[derive(Clone, Default)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
    parents: Vec<Arc<AtomicBool>>,
    deadline: Option<Instant>,
}

impl CancellationToken {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
            || self
                .parents
                .iter()
                .any(|parent| parent.load(Ordering::Acquire))
            || self.is_timed_out()
    }

    pub fn is_timed_out(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    /// Remaining inherited deadline, used to bound blocking HTTP operations.
    pub fn remaining_time(&self) -> Option<Duration> {
        self.deadline
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
    }

    pub fn child(&self) -> Self {
        let mut parents = self.parents.clone();
        parents.push(self.cancelled.clone());
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            parents,
            deadline: self.deadline,
        }
    }

    pub fn with_timeout(&self, duration: Duration) -> Self {
        let mut child = self.child();
        let own_deadline = Instant::now() + duration;
        child.deadline = Some(
            child
                .deadline
                .map_or(own_deadline, |current| current.min(own_deadline)),
        );
        child
    }

    /// Combine two tokens so that cancelling either one cancels the result.
    pub fn linked(first: &Self, second: &Self) -> Self {
        let mut parents = first.parents.clone();
        parents.push(first.cancelled.clone());
        parents.extend(second.parents.iter().cloned());
        parents.push(second.cancelled.clone());
        let deadline = match (first.deadline, second.deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            parents,
            deadline,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

impl ToolSchema {
    pub fn wire(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": self.name,
                "description": self.description,
                "parameters": self.parameters,
            }
        })
    }
}

/// Outcome of one tool call.
///
/// `task_uid` is `Some` only for background dispatches: the current step receives a UID
/// instead of the work's output, and the output arrives later through the inbox.
#[derive(Clone, Debug)]
pub struct ToolResult {
    pub call_id: String,
    pub name: String,
    pub content: String,
    pub error: bool,
    pub task_uid: Option<String>,
}

impl ToolResult {
    pub fn ok(call: &ToolCall, content: impl Into<String>) -> Self {
        Self {
            call_id: call.id.clone(),
            name: call.function.name.clone(),
            content: content.into(),
            error: false,
            task_uid: None,
        }
    }

    pub fn background(call: &ToolCall, uid: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            call_id: call.id.clone(),
            name: call.function.name.clone(),
            content: message.into(),
            error: false,
            task_uid: Some(uid.into()),
        }
    }

    pub fn err(call: &ToolCall, content: impl Into<String>) -> Self {
        Self {
            call_id: call.id.clone(),
            name: call.function.name.clone(),
            content: content.into(),
            error: true,
            task_uid: None,
        }
    }

    pub fn render(&self) -> String {
        format!(
            "{}: {}",
            if self.error { "ERROR" } else { "OK" },
            self.content
        )
    }
}

/// Where a tool call runs.
///
/// * `Foreground` — inline; the output is this step's tool result and nothing is queued.
/// * `BackgroundPoll` — a task with one replaceable snapshot pulled via `inspect`.
/// * `BackgroundLinear` — a task that pushes in-flight progress to the parent status feed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolExecutionMode {
    Foreground,
    BackgroundPoll,
    BackgroundLinear,
}

impl ToolExecutionMode {
    pub fn task_mode(self) -> Option<TaskMode> {
        match self {
            Self::Foreground => None,
            Self::BackgroundPoll => Some(TaskMode::Poll),
            Self::BackgroundLinear => Some(TaskMode::Linear),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ToolApproval {
    pub session_id: String,
    pub agent_id: String,
    pub depth: usize,
    pub tool_name: String,
    pub arguments: Value,
}

pub trait ApprovalHandler: Send + Sync {
    fn approve(&self, request: &ToolApproval) -> bool;
}

#[derive(Default)]
pub struct AutoApprove;

impl ApprovalHandler for AutoApprove {
    fn approve(&self, _: &ToolApproval) -> bool {
        true
    }
}

#[derive(Clone)]
pub struct ToolContext {
    pub session_id: String,
    pub agent_id: String,
    pub depth: usize,
    pub foreground: bool,
    pub config: AgentConfig,
    pub tasks: TaskStore,
    pub inbox: Inbox,
    pub runtime: crate::agent_loop::AgentRuntime,
    pub cancellation: CancellationToken,
}

impl ToolContext {
    /// Bind a registered tool identity. Agent-class retry permissions cannot be
    /// acquired through this tool entry point, even when a proxy is configured.
    pub fn network(
        &self,
        module_id: &str,
    ) -> Result<crate::network::ModuleClient, crate::network::NetworkError> {
        self.runtime.network()?.tool_module(module_id)
    }
}

pub trait Tool: Send + Sync {
    fn schema(&self) -> ToolSchema;

    fn execution_mode(&self, _call: &ToolCall) -> Result<ToolExecutionMode, String> {
        Ok(ToolExecutionMode::Foreground)
    }

    fn task_kind(&self) -> TaskKind {
        TaskKind::Background
    }

    fn requires_approval(&self) -> bool {
        false
    }

    /// How one execution of this tool is admitted by the [`crate::outbox`].
    ///
    /// The default joins the tool lane, so the call runs while a permit is free and
    /// queues in ticket order otherwise.
    ///
    /// Coordination tools that wait for another agent to make progress return
    /// [`OutboxPolicy::Bypass`]. Otherwise the narrowest budget
    /// (`max_tool_parallelism = 1`) becomes a deadlock: the parent holds the only permit
    /// while the child needs that same permit to produce the result the parent waits for.
    /// Privileged commands (`kill`, `exit`, `clear`) also bypass, because they must never
    /// wait behind queued work.
    fn outbox_policy(&self) -> OutboxPolicy {
        OutboxPolicy::default()
    }

    /// Per-call form of [`Tool::outbox_policy`].
    ///
    /// A tool whose lane requirement depends on its arguments decides here: `inspect`
    /// bypasses the lane only when `wait_ms` asks it to block, because that wait must not
    /// hold the only permit the child needs to produce the result.
    fn outbox_policy_for(&self, _call: &ToolCall) -> OutboxPolicy {
        self.outbox_policy()
    }

    /// Run the tool inline. Called only when `execution_mode` resolves to `Foreground`.
    fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String>;

    /// Run the tool on the background pool. Called only for background modes.
    ///
    /// The returned `String` becomes the task result; use `task.update` / `task.note` to
    /// publish progress while it runs.
    fn execute_background(
        &self,
        context: &ToolContext,
        call: &ToolCall,
        _task: crate::agent_loop::TaskHandle,
    ) -> Result<String, String> {
        self.execute(context, call).map(|result| result.content)
    }
}

#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: Arc<RwLock<BTreeMap<String, Arc<dyn Tool>>>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register<T: Tool + 'static>(&self, tool: T) {
        self.tools
            .write()
            .expect("tool registry poisoned")
            .insert(tool.schema().name, Arc::new(tool));
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools
            .read()
            .expect("tool registry poisoned")
            .get(name)
            .cloned()
    }

    /// Publish a complete external catalog atomically without replacing tools.
    pub(crate) fn register_batch(&self, entries: Vec<Arc<dyn Tool>>) -> Result<(), String> {
        let mut pending = BTreeMap::new();
        for tool in entries {
            if pending.insert(tool.schema().name, tool).is_some() {
                return Err("external tool catalog contains a duplicate name".into());
            }
        }
        let mut tools = self.tools.write().map_err(|_| "tool registry poisoned")?;
        if pending.keys().any(|name| tools.contains_key(name)) {
            return Err("external tool catalog conflicts with an existing tool".into());
        }
        tools.extend(pending);
        Ok(())
    }

    /// A separate registry view sharing only tool implementations, not the map.
    /// Descendant allowlists can narrow permissions but cannot mutate the parent.
    pub(crate) fn restricted(&self, names: &[String]) -> Self {
        let tools = self.tools.read().expect("tool registry poisoned");
        let selected = tools
            .iter()
            .filter(|(name, _)| names.contains(name))
            .map(|(name, tool)| (name.clone(), tool.clone()))
            .collect();
        Self {
            tools: Arc::new(RwLock::new(selected)),
        }
    }

    /// Every tool definition sent to a model carries the same optional result selector,
    /// so a newly registered tool needs no selector-specific code.
    pub fn schemas(&self) -> Vec<ToolSchema> {
        self.tools
            .read()
            .expect("tool registry poisoned")
            .values()
            .map(|tool| {
                let mut schema = tool.schema();
                schema.parameters =
                    crate::result_selector::schema_with_result_selector(&schema.parameters);
                schema
            })
            .collect()
    }

    pub fn wire_schemas(&self) -> Vec<Value> {
        self.schemas().iter().map(ToolSchema::wire).collect()
    }

    pub fn names(&self) -> Vec<String> {
        self.tools
            .read()
            .expect("tool registry poisoned")
            .keys()
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_token_follows_parent_cancellation() {
        let parent = CancellationToken::default();
        let child = parent.child();
        assert!(!child.is_cancelled());
        parent.cancel();
        assert!(child.is_cancelled());
    }

    #[test]
    fn cancelling_a_child_does_not_cancel_the_parent() {
        let parent = CancellationToken::default();
        let child = parent.child();
        child.cancel();
        assert!(child.is_cancelled());
        assert!(!parent.is_cancelled());
    }

    #[test]
    fn linked_token_cancels_when_either_side_cancels() {
        let first = CancellationToken::default();
        let second = CancellationToken::default();
        let linked = CancellationToken::linked(&first, &second);
        assert!(!linked.is_cancelled());
        second.cancel();
        assert!(linked.is_cancelled());
    }

    #[test]
    fn timeout_token_expires_without_an_explicit_cancel() {
        let token = CancellationToken::default().with_timeout(Duration::from_millis(1));
        std::thread::sleep(Duration::from_millis(5));
        assert!(token.is_timed_out());
        assert!(token.is_cancelled());
    }

    #[test]
    fn execution_mode_maps_to_task_mode() {
        assert_eq!(ToolExecutionMode::Foreground.task_mode(), None);
        assert_eq!(
            ToolExecutionMode::BackgroundPoll.task_mode(),
            Some(TaskMode::Poll)
        );
        assert_eq!(
            ToolExecutionMode::BackgroundLinear.task_mode(),
            Some(TaskMode::Linear)
        );
    }

    #[test]
    fn tool_result_render_marks_errors() {
        let call = ToolCall {
            id: "c1".into(),
            kind: "function".into(),
            function: crate::model::FunctionCall {
                name: "echo".into(),
                arguments: "{}".into(),
            },
        };
        assert_eq!(ToolResult::ok(&call, "fine").render(), "OK: fine");
        assert_eq!(ToolResult::err(&call, "boom").render(), "ERROR: boom");
        assert_eq!(
            ToolResult::background(&call, "bg-1", "queued")
                .task_uid
                .as_deref(),
            Some("bg-1")
        );
    }

    #[test]
    fn every_registered_tool_offers_the_result_selector() {
        let tools = ToolRegistry::new();
        tools.register(crate::tools::EchoTool);
        let schema = tools.schemas().remove(0);
        let properties = schema.parameters["properties"]
            .as_object()
            .expect("object properties");
        let selector = properties
            .get(crate::result_selector::RESULT_SELECTOR_KEY)
            .expect("selector property");
        assert_eq!(properties.len(), 2);
        assert_eq!(schema.parameters["required"], serde_json::json!(["text"]));
        // 外層 schema 照原樣保留：EchoTool 沒宣告 additionalProperties，包裝層不能替它發明一個
        assert!(
            schema.parameters.get("additionalProperties").is_none(),
            "the wrapper must not invent outer keywords: {}",
            schema.parameters
        );
        assert_eq!(selector["type"], "object");
        assert_eq!(selector["additionalProperties"], false);
        assert_eq!(selector["required"], json!(["mode"]));
        assert_eq!(selector["properties"]["mode"]["enum"][0], "json_pointer");
        assert_eq!(selector["properties"]["mode"]["enum"][2], "line_match");
    }
}

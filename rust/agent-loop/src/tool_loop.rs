use crate::inbox::ToolBlocked;
use crate::model::ToolCall;
use crate::task_key;
use crate::tool::{CancellationToken, Tool, ToolContext, ToolExecutionMode, ToolResult};
use std::cell::Cell;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

/// Result text for a call that was skipped before it started.
///
/// The original call ID is kept, so a skipped call still answers its assistant tool call
/// exactly once and in call order. The reasons stay distinguishable so a host can tell a
/// feedback preemption apart from a cancellation or an expired inherited deadline.
///
/// The expired wording keeps the "timed out" / "cancellation requested" phrasing of the
/// batch-level timeout. A worker that starts after its inherited deadline and a batch timer
/// that fires at that same deadline race each other, and both paths must read as a timeout.
const SKIPPED_INTERRUPT: &str = "tool call skipped before execution: feedback interrupt pending";
const SKIPPED_EXPIRED: &str =
    "tool timed out before execution; cancellation requested: inherited deadline expired";
const SKIPPED_CANCELLED: &str = "tool batch cancelled";

/// One tool result and whether the foreground body or background dispatch began.
pub(crate) struct ToolExecution {
    pub(crate) result: ToolResult,
    pub(crate) started: bool,
}

/// The start and timeout paths race for the same slot. Once closed, a worker
/// that has yet to claim the slot cannot start after the batch returns.
#[derive(Default)]
struct ExecutionStart(AtomicU8);

impl ExecutionStart {
    const READY: u8 = 0;
    const STARTED: u8 = 1;
    const CLOSED: u8 = 2;

    fn begin(&self) -> bool {
        self.0
            .compare_exchange(
                Self::READY,
                Self::STARTED,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
    }

    fn close(&self) -> bool {
        self.0.compare_exchange(
            Self::READY,
            Self::CLOSED,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) == Err(Self::STARTED)
    }
}

thread_local! { static ON_TOOL_WORKER: Cell<bool> = const { Cell::new(false) }; }

struct ToolWorkerGuard(bool);
impl ToolWorkerGuard {
    fn enter() -> Self {
        Self(ON_TOOL_WORKER.with(|flag| flag.replace(true)))
    }
}
impl Drop for ToolWorkerGuard {
    fn drop(&mut self) {
        ON_TOOL_WORKER.with(|flag| flag.set(self.0));
    }
}

/// Tool-call phase, separate from the dialogue loop so foreground and background
/// routing stays explicit and result ordering is deterministic.
///
/// Foreground calls run here and their output goes straight back as the tool result of
/// the current step. Background calls only reserve a task and return its UID; the work
/// runs on the background pool and reports through the inbox.
///
/// Feedback preemption is admission-based. A call that has not been admitted yet is skipped
/// once an interrupt is queued, while a call that already holds an admission guard keeps
/// running: feedback alone never cancels work that has started. Every skip still produces a
/// result carrying the original call ID, so each tool call is answered exactly once and in
/// order.
pub struct ToolLoop;
impl ToolLoop {
    pub fn execute_batch(context: &ToolContext, calls: &[ToolCall]) -> Vec<ToolResult> {
        Self::execute_batch_tracked(context, calls)
            .into_iter()
            .map(|execution| execution.result)
            .collect()
    }

    pub(crate) fn execute_batch_tracked(
        context: &ToolContext,
        calls: &[ToolCall],
    ) -> Vec<ToolExecution> {
        if calls.is_empty() {
            return Vec::new();
        }

        // Calls originating inside a tool worker run inline. This prevents a sub-agent
        // from occupying every worker while waiting for work queued to the same pool.
        if ON_TOOL_WORKER.with(Cell::get)
            || context
                .runtime
                .is_managed_subagent(&context.session_id, &context.agent_id)
        {
            let _worker_guard = ToolWorkerGuard::enter();
            return calls
                .iter()
                .map(|call| {
                    let mut nested = context.clone();
                    nested.cancellation = context.cancellation.child();
                    let start = ExecutionStart::default();
                    let result = Self::execute_one_tracked(&nested, call, &start);
                    ToolExecution {
                        result,
                        started: start.close(),
                    }
                })
                .collect();
        }

        let starts: Arc<[ExecutionStart]> = (0..calls.len())
            .map(|_| ExecutionStart::default())
            .collect::<Vec<_>>()
            .into();
        let mut ordered: Vec<Option<ToolResult>> = vec![None; calls.len()];
        let width = context.config.max_tool_parallelism.max(1);
        for base in (0..calls.len()).step_by(width) {
            // Safe boundary: no call of this chunk is admitted yet, so an interrupt that is
            // already queued skips the remainder instead of starting new side effects. Calls
            // of an earlier chunk are untouched here: they hold their admission guard and are
            // left to finish or to hit their own deadline.
            if let Some(reason) = Self::blocked(context) {
                for index in base..calls.len() {
                    ordered[index] = Some(Self::skipped(&calls[index], reason));
                }
                break;
            }
            let end = (base + width).min(calls.len());
            let pool = context.runtime.tool_pool();
            let (sender, receiver) = mpsc::channel();
            let timeout = context.config.tool_timeout_millis;
            let chunk = if timeout == 0 {
                context.cancellation.child()
            } else {
                context
                    .cancellation
                    .with_timeout(Duration::from_millis(timeout))
            };
            for (offset, call) in calls[base..end].iter().cloned().enumerate() {
                let index = base + offset;
                let tx = sender.clone();
                let starts = starts.clone();
                let mut ctx = context.clone();
                ctx.cancellation = chunk.child();
                pool.execute(move || {
                    let _guard = ToolWorkerGuard::enter();
                    let result = Self::execute_one_tracked(&ctx, &call, &starts[index]);
                    let _ = tx.send((index, result));
                });
            }
            drop(sender);
            let mut remaining = end - base;
            while remaining > 0 {
                let received = match chunk.remaining_time() {
                    Some(remaining) => receiver.recv_timeout(remaining),
                    None => receiver
                        .recv()
                        .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                };
                match received {
                    Ok((index, result)) => {
                        ordered[index] = Some(result);
                        remaining -= 1;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        chunk.cancel();
                        let error = if context.cancellation.is_timed_out() {
                            "tool timed out at the inherited deadline; cancellation requested"
                                .into()
                        } else {
                            format!("tool timed out after {timeout}ms; cancellation requested")
                        };
                        for index in base..end {
                            if ordered[index].is_none() {
                                starts[index].close();
                                ordered[index] =
                                    Some(ToolResult::err(&calls[index], error.clone()));
                            }
                        }
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
        ordered
            .into_iter()
            .zip(calls)
            .zip(starts.iter())
            .map(|((result, call), start)| ToolExecution {
                result: result
                    .unwrap_or_else(|| ToolResult::err(call, "tool worker returned no result")),
                started: start.close(),
            })
            .collect()
    }

    pub fn execute_one(context: &ToolContext, call: &ToolCall) -> ToolResult {
        Self::execute_one_tracked(context, call, &ExecutionStart::default())
    }

    fn execute_one_tracked(
        context: &ToolContext,
        call: &ToolCall,
        start: &ExecutionStart,
    ) -> ToolResult {
        if let Some(reason) = Self::blocked(context) {
            return Self::skipped(call, reason);
        }
        let arguments = match call.parsed_arguments() {
            Ok(value) => value,
            Err(error) => return ToolResult::err(call, error),
        };
        let name = &call.function.name;
        if !context
            .runtime
            .tool_allowed(&context.session_id, &context.agent_id, name)
        {
            return ToolResult::err(
                call,
                "tool is not allowed by this agent's inherited tool whitelist",
            );
        }
        let Some(tool) = context.runtime.tools().get(name) else {
            return ToolResult::err(
                call,
                format!(
                    "unknown tool: {name}; available tools: {}",
                    context
                        .runtime
                        .agent_tools(&context.session_id, &context.agent_id)
                        .names()
                        .join(", ")
                ),
            );
        };
        let execution_mode = match tool.execution_mode(call) {
            Ok(mode) => mode,
            Err(error) => return ToolResult::err(call, error),
        };

        if execution_mode == ToolExecutionMode::Foreground {
            if tool.requires_approval() && !context.runtime.authorize(context, name, arguments) {
                return ToolResult::err(call, format!("approval denied for tool {name}"));
            }
            let mut foreground = context.clone();
            if context.config.tool_timeout_millis != 0 {
                foreground.cancellation = context
                    .cancellation
                    .with_timeout(Duration::from_millis(context.config.tool_timeout_millis));
            }
            // Recheck the deadline and queue after approval. Hold the guard through `execute`
            // so a timed-out tool is still tracked until its body exits.
            let _admission = match foreground.inbox.admit_tool(
                &foreground.session_id,
                &foreground.agent_id,
                &foreground.cancellation,
            ) {
                Ok(admission) => admission,
                Err(reason) => return Self::skipped(call, reason),
            };
            if !start.begin() {
                return Self::skipped(call, ToolBlocked::TimedOut);
            }
            // The shared budget is taken last: approval and admission may wait a long time,
            // and neither may hold a slot that another agent needs to make progress.
            let _slot = match Self::slot(&foreground, tool.as_ref(), name) {
                Ok(slot) => slot,
                Err(error) => return ToolResult::err(call, error),
            };
            return match tool.execute(&foreground, call) {
                Ok(result) => result,
                Err(error) => ToolResult::err(call, error),
            };
        }

        let Some(mode) = execution_mode.task_mode() else {
            return ToolResult::err(call, "invalid background execution mode");
        };
        let task_kind = tool.task_kind();
        // A child may finish before detached work reaches its worker. Resolve
        // its approval while the owning conversation is still running, rather
        // than enqueueing an unanswerable request against a Completed round.
        let approval_resolved = tool.requires_approval()
            && context
                .runtime
                .is_managed_subagent(&context.session_id, &context.agent_id);
        if approval_resolved && !context.runtime.authorize(context, name, arguments) {
            return ToolResult::err(call, format!("approval denied for tool {name}"));
        }
        let task_context = context.clone();
        let task_call = call.clone();
        let tool_for_task = tool.clone();
        let idempotency_key =
            task_key::idempotency_key_for_call(&context.session_id, &context.agent_id, call)
                .unwrap_or_default();
        let spec = crate::agent_loop::TaskSpec::new(
            task_kind,
            mode,
            format!("{}:{}", call.function.name, call.id),
        )
        .with_idempotency_key(idempotency_key);
        // Admission covers dispatch only. Once the task is accepted it owns its own handle
        // and keeps running on the background pool, so the guard is released right after
        // `dispatch_task` returns and a later interrupt cannot retroactively cancel it. The
        // approval callback inside the work closure runs later, on the worker, so no host
        // callback happens while the mailbox lock is held.
        let admission = match context.inbox.admit_tool(
            &context.session_id,
            &context.agent_id,
            &context.cancellation,
        ) {
            Ok(admission) => admission,
            Err(reason) => return Self::skipped(call, reason),
        };
        if !start.begin() {
            return Self::skipped(call, ToolBlocked::TimedOut);
        }
        let dispatch = match context.runtime.dispatch_task(
            context.session_id.clone(),
            context.agent_id.clone(),
            spec,
            move |handle| {
                if tool_for_task.requires_approval()
                    && !approval_resolved
                    && !task_context.runtime.authorize(
                        &task_context,
                        &task_call.function.name,
                        task_call.parsed_arguments()?,
                    )
                {
                    return Err(format!(
                        "approval denied for tool {}",
                        task_call.function.name
                    ));
                }
                // Background bodies share the same budget as foreground ones. The slot is
                // held only while the body runs, never while the task waits in a queue.
                let slot_cancellation = CancellationToken::linked(
                    &task_context.cancellation,
                    &handle.cancellation_token(),
                );
                let _slot = if tool_for_task.uses_tool_slot() {
                    match task_context.runtime.acquire_tool_slot(&slot_cancellation) {
                        Ok(slot) => Some(slot),
                        Err(wait) => return Err(wait.message(&task_call.function.name)),
                    }
                } else {
                    None
                };
                tool_for_task.execute_background(&task_context, &task_call, handle)
            },
        ) {
            Ok(dispatch) => dispatch,
            Err(error) => return ToolResult::err(call, error),
        };
        drop(admission);
        let mode_text = mode.as_str();
        let content = if dispatch.reused {
            format!(
                "Background task already dispatched; task_uid={}. Reusing the existing {} task. Use query_task to inspect its status.",
                dispatch.uid, mode_text
            )
        } else {
            format!(
                "Background task dispatched; task_uid={} mode={}. Use query_task to inspect its status.",
                dispatch.uid, mode_text
            )
        };
        ToolResult::background(call, dispatch.uid, content)
    }

    /// Take a shared execution slot for one tool body, unless the tool coordinates other
    /// agents instead of doing work.
    fn slot(
        context: &ToolContext,
        tool: &dyn Tool,
        name: &str,
    ) -> Result<Option<crate::tool_slots::ToolSlot>, String> {
        if !tool.uses_tool_slot() {
            return Ok(None);
        }
        context
            .runtime
            .acquire_tool_slot(&context.cancellation)
            .map(Some)
            .map_err(|wait| wait.message(name))
    }

    fn blocked(context: &ToolContext) -> Option<ToolBlocked> {
        context.inbox.tool_blocked(
            &context.session_id,
            &context.agent_id,
            &context.cancellation,
        )
    }

    pub(crate) fn skipped(call: &ToolCall, reason: ToolBlocked) -> ToolResult {
        ToolResult::err(
            call,
            match reason {
                ToolBlocked::TimedOut => SKIPPED_EXPIRED,
                ToolBlocked::Cancelled => SKIPPED_CANCELLED,
                ToolBlocked::Interrupt => SKIPPED_INTERRUPT,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_loop::AgentRuntime;
    use crate::config::AgentConfig;
    use crate::model::{FunctionCall, Message, ModelClient, ModelFailure, ModelFailureKind, Reply};
    use crate::tool::{
        ApprovalHandler, CancellationToken, Tool, ToolApproval, ToolRegistry, ToolSchema,
    };
    use crate::{Inbox, TaskStore};
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    /// The tool phase never calls the model, so any call here is a bug.
    struct NoModel;
    impl ModelClient for NoModel {
        fn complete(
            &self,
            _: &[Message],
            _: &[Value],
            _: &AgentConfig,
        ) -> Result<Reply, ModelFailure> {
            Err(ModelFailure::new(
                ModelFailureKind::Fatal,
                "model must not be called from the tool phase",
            ))
        }
    }

    fn runtime(config: AgentConfig, tools: ToolRegistry) -> AgentRuntime {
        AgentRuntime::new(config, Arc::new(NoModel), tools)
    }

    fn context(runtime: &AgentRuntime) -> ToolContext {
        ToolContext {
            session_id: "session".into(),
            agent_id: "parent".into(),
            depth: 0,
            foreground: true,
            config: runtime.config().clone(),
            tasks: runtime.tasks().clone(),
            inbox: runtime.inbox().clone(),
            runtime: runtime.clone(),
            cancellation: CancellationToken::default(),
        }
    }

    fn call(id: &str, name: &str, args: Value) -> ToolCall {
        ToolCall {
            id: id.into(),
            kind: "function".into(),
            function: FunctionCall {
                name: name.into(),
                arguments: serde_json::to_string(&args).unwrap(),
            },
        }
    }

    /// Echoes `text` after `millis`, so execution order can differ from call order.
    struct DelayedEcho {
        executions: Arc<AtomicUsize>,
    }
    impl DelayedEcho {
        fn new() -> Self {
            Self {
                executions: Arc::new(AtomicUsize::new(0)),
            }
        }
    }
    impl Tool for DelayedEcho {
        fn schema(&self) -> ToolSchema {
            ToolSchema {
                name: "delayed_echo".into(),
                description: "echo after a delay".into(),
                parameters: json!({"type":"object","properties":{"text":{"type":"string"},"millis":{"type":"integer"}}}),
            }
        }
        fn requires_approval(&self) -> bool {
            true
        }
        fn execute(&self, _: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
            self.executions.fetch_add(1, Ordering::AcqRel);
            let args = call.parsed_arguments()?;
            let millis = args.get("millis").and_then(Value::as_u64).unwrap_or(0);
            thread::sleep(Duration::from_millis(millis));
            Ok(ToolResult::ok(
                call,
                args.get("text").and_then(Value::as_str).unwrap_or_default(),
            ))
        }
    }

    #[test]
    fn results_keep_call_order_even_when_execution_order_differs() {
        let tools = ToolRegistry::new();
        tools.register(DelayedEcho::new());
        let runtime = runtime(AgentConfig::default(), tools);
        let context = context(&runtime);

        let calls = vec![
            call("a", "delayed_echo", json!({"text": "slow", "millis": 60})),
            call("b", "delayed_echo", json!({"text": "fast", "millis": 1})),
        ];
        let results = ToolLoop::execute_batch(&context, &calls);

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].call_id, "a");
        assert!(results[0].content.contains("slow"));
        assert_eq!(results[1].call_id, "b");
        assert!(results[1].content.contains("fast"));
    }

    #[test]
    fn unknown_tool_is_reported_with_the_available_names() {
        let tools = ToolRegistry::new();
        tools.register(DelayedEcho::new());
        let runtime = runtime(AgentConfig::default(), tools);
        let context = context(&runtime);

        let result = ToolLoop::execute_one(&context, &call("c", "missing", json!({})));
        assert!(result.error);
        assert!(result.content.contains("unknown tool: missing"));
        assert!(result.content.contains("delayed_echo"));
    }

    #[test]
    fn invalid_arguments_fail_before_the_tool_runs() {
        let tools = ToolRegistry::new();
        let echo = DelayedEcho::new();
        let executions = echo.executions.clone();
        tools.register(echo);
        let runtime = runtime(AgentConfig::default(), tools);
        let context = context(&runtime);

        let mut broken = call("c", "delayed_echo", json!({}));
        broken.function.arguments = "{not json".into();
        let result = ToolLoop::execute_one(&context, &broken);

        assert!(result.error);
        assert!(result.content.contains("invalid JSON arguments"));
        assert_eq!(executions.load(Ordering::Acquire), 0);
    }

    #[test]
    fn tool_timeout_returns_an_error_and_requests_cancellation() {
        let tools = ToolRegistry::new();
        tools.register(DelayedEcho::new());
        let config = AgentConfig {
            tool_timeout_millis: 20,
            ..AgentConfig::default()
        };
        let runtime = runtime(config, tools);
        let context = context(&runtime);

        let results = ToolLoop::execute_batch(
            &context,
            &[call("c", "delayed_echo", json!({"millis": 400}))],
        );
        assert_eq!(results.len(), 1);
        assert!(results[0].error);
        assert!(results[0].content.contains("timed out"));
        assert!(results[0].content.contains("cancellation requested"));
    }

    #[test]
    fn cancelled_batch_short_circuits_remaining_calls() {
        let tools = ToolRegistry::new();
        let echo = DelayedEcho::new();
        let executions = echo.executions.clone();
        tools.register(echo);
        let runtime = runtime(AgentConfig::default(), tools);
        let context = context(&runtime);
        context.cancellation.cancel();

        let calls = vec![call("a", "delayed_echo", json!({"text": "x"}))];
        let results = ToolLoop::execute_batch(&context, &calls);

        assert_eq!(results.len(), 1);
        assert!(results[0].error);
        assert!(results[0].content.contains("cancelled"));
        assert_eq!(executions.load(Ordering::Acquire), 0);
    }

    #[test]
    fn a_tool_body_waits_for_the_shared_budget_across_agents() {
        let tools = ToolRegistry::new();
        let echo = DelayedEcho::new();
        let executions = echo.executions.clone();
        tools.register(echo);
        let config = AgentConfig {
            max_tool_parallelism: 1,
            tool_timeout_millis: 0,
            ..AgentConfig::default()
        };
        let runtime = runtime(config, tools);

        // Another agent — the root, or a sibling child — owns the only slot.
        let held = runtime
            .acquire_tool_slot(&CancellationToken::default())
            .expect("the budget starts free");
        assert_eq!(runtime.available_tool_slots(), 0);

        let mut context = context(&runtime);
        context.agent_id = "agent-sibling".into();
        let token = context.cancellation.clone();
        let batch = thread::spawn(move || {
            ToolLoop::execute_batch(
                &context,
                &[call("a", "delayed_echo", json!({"text": "x"}))],
            )
        });
        thread::sleep(Duration::from_millis(40));
        token.cancel();
        let results = batch.join().expect("the batch finished after cancellation");
        assert_eq!(results.len(), 1);
        assert!(results[0].error, "{:?}", results[0]);
        assert!(
            results[0].content.contains("shared tool execution slot"),
            "the body must never start without a slot: {}",
            results[0].content
        );
        assert_eq!(executions.load(Ordering::Acquire), 0);

        drop(held);
        assert_eq!(runtime.available_tool_slots(), 1);
    }

    #[test]
    fn a_foreground_tool_releases_its_slot_even_when_it_returns_an_error() {
        struct Failing;
        impl Tool for Failing {
            fn schema(&self) -> ToolSchema {
                ToolSchema {
                    name: "failing".into(),
                    description: "always fails".into(),
                    parameters: json!({"type":"object"}),
                }
            }
            fn execute(&self, _: &ToolContext, _: &ToolCall) -> Result<ToolResult, String> {
                Err("boom".into())
            }
        }
        let tools = ToolRegistry::new();
        tools.register(Failing);
        let config = AgentConfig {
            max_tool_parallelism: 1,
            ..AgentConfig::default()
        };
        let runtime = runtime(config, tools);
        let context = context(&runtime);

        let result = ToolLoop::execute_one(&context, &call("a", "failing", json!({})));
        assert!(result.error);
        assert_eq!(
            runtime.available_tool_slots(),
            1,
            "a failed body must not leak its shared slot"
        );
    }

    struct CancelDuringApproval(CancellationToken);

    impl ApprovalHandler for CancelDuringApproval {
        fn approve(&self, _: &ToolApproval) -> bool {
            self.0.cancel();
            true
        }
    }

    #[test]
    fn rechecks_cancellation_at_admission_after_approval() {
        let tools = ToolRegistry::new();
        let echo = DelayedEcho::new();
        let executions = echo.executions.clone();
        tools.register(echo);
        let token = CancellationToken::default();
        let runtime = AgentRuntime::with_components(
            AgentConfig::default(),
            Arc::new(NoModel),
            tools,
            TaskStore::new(),
            Inbox::new(),
            Arc::new(CancelDuringApproval(token.clone())),
        );
        let mut context = context(&runtime);
        context.cancellation = token;

        let result = ToolLoop::execute_one(&context, &call("a", "delayed_echo", json!({})));
        assert!(result.error && result.content.contains("cancelled"));
        assert_eq!(executions.load(Ordering::Acquire), 0);
    }

    /// Runs a nested batch from inside a tool worker.
    struct NestedBatch;
    impl Tool for NestedBatch {
        fn schema(&self) -> ToolSchema {
            ToolSchema {
                name: "nested_batch".into(),
                description: "dispatch a nested tool batch".into(),
                parameters: json!({"type":"object"}),
            }
        }
        fn execute(&self, context: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
            let inner = vec![call_for_nested()];
            let results = ToolLoop::execute_batch(context, &inner);
            let text = results
                .first()
                .map(|result| result.content.clone())
                .unwrap_or_default();
            Ok(ToolResult::ok(call, format!("nested: {text}")))
        }
    }

    fn call_for_nested() -> ToolCall {
        ToolCall {
            id: "inner".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "delayed_echo".into(),
                arguments: json!({"text": "inner-result", "millis": 1}).to_string(),
            },
        }
    }

    #[test]
    fn nested_batches_run_inline_so_a_single_worker_cannot_deadlock() {
        let tools = ToolRegistry::new();
        tools.register(DelayedEcho::new());
        tools.register(NestedBatch);
        let config = AgentConfig {
            max_tool_parallelism: 1,
            ..AgentConfig::default()
        };
        let runtime = runtime(config, tools);
        let context = context(&runtime);

        let results =
            ToolLoop::execute_batch(&context, &[call("outer", "nested_batch", json!({}))]);
        assert_eq!(results.len(), 1);
        assert!(
            !results[0].error,
            "nested batch must not deadlock: {}",
            results[0].content
        );
        assert!(results[0].content.contains("inner-result"));
    }
}

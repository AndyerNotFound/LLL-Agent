use crate::model::ToolCall;
use crate::task_key;
use crate::tool::{CancellationToken, ToolContext, ToolExecutionMode, ToolResult};
use std::cell::Cell;
use std::sync::mpsc;
use std::time::{Duration, Instant};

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
pub struct ToolLoop;
impl ToolLoop {
    pub fn execute_batch(context: &ToolContext, calls: &[ToolCall]) -> Vec<ToolResult> {
        if calls.is_empty() {
            return Vec::new();
        }

        // Calls originating inside a tool worker run inline. This prevents a sub-agent
        // from occupying every worker while waiting for work queued to the same pool.
        if ON_TOOL_WORKER.with(Cell::get) {
            return calls
                .iter()
                .map(|call| {
                    if context.cancellation.is_cancelled() {
                        ToolResult::err(call, "tool batch cancelled")
                    } else {
                        let mut nested = context.clone();
                        nested.cancellation = context.cancellation.child();
                        Self::execute_one(&nested, call)
                    }
                })
                .collect();
        }

        let mut ordered: Vec<Option<ToolResult>> = vec![None; calls.len()];
        let width = context.config.max_tool_parallelism.max(1);
        for base in (0..calls.len()).step_by(width) {
            if context.cancellation.is_cancelled() {
                for index in base..calls.len() {
                    ordered[index] = Some(ToolResult::err(&calls[index], "tool batch cancelled"));
                }
                break;
            }
            let end = (base + width).min(calls.len());
            let pool = context.runtime.tool_pool();
            let (sender, receiver) = mpsc::channel();
            let tokens: Vec<CancellationToken> = calls[base..end]
                .iter()
                .map(|_| {
                    if context.config.tool_timeout_millis == 0 {
                        context.cancellation.child()
                    } else {
                        context
                            .cancellation
                            .with_timeout(Duration::from_millis(context.config.tool_timeout_millis))
                    }
                })
                .collect();
            let started: Vec<Instant> = (base..end).map(|_| Instant::now()).collect();
            for index in base..end {
                let call = calls[index].clone();
                let tx = sender.clone();
                let mut ctx = context.clone();
                ctx.cancellation = tokens[index - base].clone();
                pool.execute(move || {
                    let _guard = ToolWorkerGuard::enter();
                    let result = Self::execute_one(&ctx, &call);
                    let _ = tx.send((index, result));
                });
            }
            drop(sender);
            let mut remaining = end - base;
            while remaining > 0 {
                let received = if context.config.tool_timeout_millis == 0 {
                    receiver.recv().ok()
                } else {
                    let nearest = (base..end)
                        .filter(|index| ordered[*index].is_none())
                        .map(|index| {
                            started[index - base]
                                + Duration::from_millis(context.config.tool_timeout_millis)
                        })
                        .min()
                        .unwrap_or_else(Instant::now);
                    receiver
                        .recv_timeout(nearest.saturating_duration_since(Instant::now()))
                        .ok()
                };
                match received {
                    Some((index, result)) if ordered[index].is_none() => {
                        ordered[index] = Some(result);
                        remaining -= 1;
                    }
                    Some(_) => {}
                    None => {
                        if context.config.tool_timeout_millis == 0 {
                            break;
                        }
                        let now = Instant::now();
                        for index in base..end {
                            if ordered[index].is_none()
                                && now
                                    >= started[index - base]
                                        + Duration::from_millis(context.config.tool_timeout_millis)
                            {
                                tokens[index - base].cancel();
                                ordered[index] = Some(ToolResult::err(
                                    &calls[index],
                                    format!(
                                        "tool timed out after {}ms; cancellation requested",
                                        context.config.tool_timeout_millis
                                    ),
                                ));
                                remaining -= 1;
                            }
                        }
                    }
                }
            }
        }
        ordered
            .into_iter()
            .zip(calls)
            .map(|(result, call)| {
                result.unwrap_or_else(|| ToolResult::err(call, "tool worker returned no result"))
            })
            .collect()
    }

    pub fn execute_one(context: &ToolContext, call: &ToolCall) -> ToolResult {
        let arguments = match call.parsed_arguments() {
            Ok(value) => value,
            Err(error) => return ToolResult::err(call, error),
        };
        let name = &call.function.name;
        let Some(tool) = context.runtime.tools().get(name) else {
            return ToolResult::err(
                call,
                format!(
                    "unknown tool: {name}; available tools: {}",
                    context.runtime.tools().names().join(", ")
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
            return match tool.execute(&foreground, call) {
                Ok(result) => result,
                Err(error) => ToolResult::err(call, error),
            };
        }

        let Some(mode) = execution_mode.task_mode() else {
            return ToolResult::err(call, "invalid background execution mode");
        };
        let task_kind = tool.task_kind();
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
        let dispatch = match context.runtime.dispatch_task(
            context.session_id.clone(),
            context.agent_id.clone(),
            spec,
            move |handle| {
                if tool_for_task.requires_approval()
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
                tool_for_task.execute_background(&task_context, &task_call, handle)
            },
        ) {
            Ok(dispatch) => dispatch,
            Err(error) => return ToolResult::err(call, error),
        };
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_loop::AgentRuntime;
    use crate::config::AgentConfig;
    use crate::model::{FunctionCall, Message, ModelClient, ModelFailure, ModelFailureKind, Reply};
    use crate::tool::{Tool, ToolRegistry, ToolSchema};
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

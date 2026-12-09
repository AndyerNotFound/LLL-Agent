//! Handoff between normalized model replies, tool execution, and addressed inbox traffic.
//!
//! Model adapters own wire-protocol parsing (JSON/SSE) and produce [`Reply`]. The
//! harness classifies that normalized reply, forwards tool calls to [`ToolLoop`], and
//! turns tool and inbox outcomes back into conversation messages. Execution policy
//! such as approval, cancellation, deadlines, and foreground/background routing stays
//! in the existing tool layer.

use crate::inbox::{Inbox, TaskStatusUpdate, ToolTake};
use crate::model::{Message, Reply, ToolCall, Usage};
use crate::task_list::TaskListNotice;
use crate::tool::{ToolContext, ToolResult};
use crate::tool_detail::{take_arguments, take_text, ToolDetail};
use crate::tool_loop::{ToolExecution, ToolLoop};

/// A normalized assistant reply split into its conversational and dispatch parts.
///
/// The original assistant message is kept intact for model history, including text
/// accompanying tool calls. `tool_calls` preserves the provider's order and IDs.
#[derive(Clone, Debug)]
pub struct HarnessReply {
    pub assistant_message: Message,
    pub tool_calls: Vec<ToolCall>,
    pub text: String,
    pub usage: Usage,
}

/// Routes normalized model output into the tool layer and brings addressed task traffic
/// back into the conversation. This type is stateless; runtime state remains host-owned.
pub struct Harness;

impl Harness {
    /// Classify a validated model reply without changing its assistant message.
    pub fn receive(reply: Reply) -> HarnessReply {
        let tool_calls = reply.message.tool_calls.clone();
        let text = reply.message.content.clone().unwrap_or_default();
        HarnessReply {
            assistant_message: reply.message,
            tool_calls,
            text,
            usage: reply.usage,
        }
    }

    /// Optional fallback for hosts that hand the Harness an unstreamed OpenAI-compatible
    /// response body instead of a normalized [`Reply`]. Parsing stays centralized in the
    /// existing model adapter; normal AgentLoop traffic should use [`Self::receive`].
    pub fn receive_openai_json(body: &str) -> Result<HarnessReply, String> {
        crate::openai::parse_reply(body).map(Self::receive)
    }

    /// Optional fallback for hosts that hand the Harness a raw OpenAI-compatible SSE body.
    pub fn receive_openai_sse(body: &str) -> Result<HarnessReply, String> {
        crate::openai::parse_sse(body).map(Self::receive)
    }

    /// Forward tool calls to the existing execution layer and return ordered results.
    pub fn dispatch_tools(context: &ToolContext, calls: &[ToolCall]) -> Vec<ToolResult> {
        ToolLoop::execute_batch(context, calls)
    }

    /// Render tracked executions for the optimizer while retaining call order and IDs.
    pub(crate) fn dispatch_tools_tracked(
        context: &ToolContext,
        calls: &[ToolCall],
    ) -> Vec<ToolExecution> {
        ToolLoop::execute_batch_tracked(context, calls)
    }

    /// Convert tool results into assistant-history tool messages in call order.
    ///
    /// This deliberately keeps the complete outcome even when the serving provider
    /// withholds details. Only the request built for that provider is reduced; local
    /// history, compaction and a later permissive provider keep the full result.
    pub fn tool_messages(results: &[ToolResult]) -> Vec<Message> {
        results
            .iter()
            .map(|result| Message::tool(&result.call_id, &result.name, result.render()))
            .collect()
    }

    /// Build the host-facing takes for one finished tool batch.
    ///
    /// The text and request body follow the serving provider's [`ToolDetail`] policy,
    /// so the host receives a failure in full and only an acknowledgement plus a
    /// bounded partial body for a successful call. Publishing stays with the caller,
    /// which owns the session, agent and turn addressing.
    pub fn tool_takes(
        turn: u64,
        calls: &[ToolCall],
        results: &[ToolResult],
        detail: ToolDetail,
    ) -> Vec<ToolTake> {
        calls
            .iter()
            .zip(results)
            .map(|(call, result)| ToolTake {
                turn,
                tool: result.name.clone(),
                call_id: result.call_id.clone(),
                text: take_text(&result.render(), result.error, detail),
                arguments: Some(take_arguments(call, detail)),
            })
            .collect()
    }

    /// Consume only low-priority task-list notes addressed to this agent.
    ///
    /// These stay separate from [`Self::collect_inbox`] so the prompt builder can place
    /// them after tool results and drop them first under context pressure.
    pub fn collect_task_notes(
        inbox: &Inbox,
        session_id: &str,
        agent_id: &str,
    ) -> Vec<TaskListNotice> {
        inbox.drain_task_notes_for(session_id, agent_id)
    }

    /// Consume only status updates and terminal messages addressed to this agent.
    /// Other agents' inbox traffic remains queued for their own loops.
    pub fn collect_inbox(inbox: &Inbox, session_id: &str, agent_id: &str) -> Vec<Message> {
        let mut messages: Vec<_> = inbox
            .drain_status_for(session_id, agent_id)
            .into_iter()
            .map(|update| Message::system(render_status_update(&update)))
            .collect();
        messages.extend(
            inbox
                .drain_messages_for(session_id, agent_id)
                .into_iter()
                .map(|item| Message::system(item.content)),
        );
        messages
    }
}

fn render_status_update(update: &TaskStatusUpdate) -> String {
    format!(
        "[background task progress] uid={} agent={} status={} revision={}",
        update.uid,
        update.agent_id,
        update.state.as_str(),
        update.revision
    )
}

#[cfg(test)]
mod tests {
    use super::Harness;
    use crate::agent_loop::AgentRuntime;
    use crate::config::AgentConfig;
    use crate::inbox::{Inbox, TaskStatusUpdate};
    use crate::model::{
        Message, ModelClient, ModelFailure, ModelFailureKind, Reply, ToolCall, Usage,
    };
    use crate::task::{TaskKind, TaskMode, TaskState};
    use crate::tool::{CancellationToken, ToolContext, ToolRegistry, ToolResult};
    use crate::tool_detail::ToolDetail;
    use crate::tools::EchoTool;
    use crate::RunStatus;
    use serde_json::{json, Value};
    use std::sync::Arc;

    fn tool_call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            kind: "function".into(),
            function: crate::model::FunctionCall {
                name: name.into(),
                arguments: arguments.into(),
            },
        }
    }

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
                "Harness dispatch test must not call the model",
            ))
        }
    }

    struct ReplySequence(std::sync::Mutex<std::collections::VecDeque<Reply>>);

    impl ModelClient for ReplySequence {
        fn complete(
            &self,
            _: &[Message],
            _: &[Value],
            _: &AgentConfig,
        ) -> Result<Reply, ModelFailure> {
            self.0.lock().unwrap().pop_front().ok_or_else(|| {
                ModelFailure::new(ModelFailureKind::Fatal, "no scripted reply remains")
            })
        }
    }

    #[test]
    fn raw_json_and_sse_fallbacks_use_the_existing_openai_parsers() {
        let json = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call-json",
                        "type": "function",
                        "function": {
                            "name": "echo",
                            "arguments": r#"{"text":"from-json"}"#
                        }
                    }]
                }
            }]
        })
        .to_string();
        let routed_json = Harness::receive_openai_json(&json).unwrap();
        assert_eq!(routed_json.tool_calls[0].id, "call-json");
        assert_eq!(
            routed_json.tool_calls[0].parsed_arguments().unwrap()["text"],
            "from-json"
        );

        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"from-sse\"}}]}\n\ndata: [DONE]\n";
        let routed_sse = Harness::receive_openai_sse(sse).unwrap();
        assert_eq!(routed_sse.text, "from-sse");
        assert!(routed_sse.tool_calls.is_empty());
    }

    #[test]
    fn agent_loop_hands_model_tool_calls_through_harness_and_back() {
        let model = ReplySequence(std::sync::Mutex::new(std::collections::VecDeque::from(
            vec![
                Reply {
                    message: Message::assistant_calls(
                        None,
                        vec![tool_call("loop-echo", "echo", r#"{"text":"world result"}"#)],
                    ),
                    usage: Usage::default(),
                },
                Reply {
                    message: Message::assistant("world observed"),
                    usage: Usage::default(),
                },
            ],
        )));
        let tools = ToolRegistry::new();
        tools.register(EchoTool);
        let runtime = AgentRuntime::new(AgentConfig::default(), Arc::new(model), tools);
        let mut agent = runtime.new_loop("session", "agent", 0, true);

        let result = agent.run(Some("use the echo tool"));

        assert_eq!(result.status, RunStatus::Completed);
        assert_eq!(result.steps, 2);
        assert!(result.messages.iter().any(|message| {
            message.tool_call_id.as_deref() == Some("loop-echo")
                && message
                    .content
                    .as_deref()
                    .is_some_and(|text| text.contains("OK: world result"))
        }));
        assert_eq!(result.output, "world observed");
    }

    #[test]
    fn tool_dispatch_uses_registry_and_preserves_call_ids_in_tool_messages() {
        let tools = ToolRegistry::new();
        tools.register(EchoTool);
        let runtime = AgentRuntime::new(AgentConfig::default(), Arc::new(NoModel), tools);
        let context = ToolContext {
            session_id: "session".into(),
            agent_id: "agent".into(),
            depth: 0,
            foreground: true,
            config: runtime.config().clone(),
            tasks: runtime.tasks().clone(),
            inbox: runtime.inbox().clone(),
            runtime: runtime.clone(),
            cancellation: CancellationToken::default(),
        };
        let calls = [
            tool_call("echo-1", "echo", r#"{"text":"hello"}"#),
            tool_call("echo-2", "echo", r#"{"text":"world"}"#),
        ];

        let results = Harness::dispatch_tools(&context, &calls);
        let messages = Harness::tool_messages(&results);

        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].tool_call_id.as_deref(), Some("echo-1"));
        assert!(messages[0]
            .content
            .as_deref()
            .unwrap()
            .contains("OK: hello"));
        assert_eq!(messages[1].tool_call_id.as_deref(), Some("echo-2"));
        assert!(messages[1]
            .content
            .as_deref()
            .unwrap()
            .contains("OK: world"));
    }

    #[test]
    fn host_takes_apply_the_serving_provider_policy() {
        let calls = [tool_call("echo-1", "echo", r#"{"text":"hello"}"#)];
        let results = [ToolResult::ok(&calls[0], "hello")];

        let full = Harness::tool_takes(4, &calls, &results, ToolDetail::Full);
        assert_eq!(full.len(), 1);
        assert_eq!(full[0].turn, 4);
        assert_eq!(full[0].text, "OK: hello");
        assert_eq!(full[0].arguments.as_deref(), Some(r#"{"text":"hello"}"#));

        let reduced = Harness::tool_takes(4, &calls, &results, ToolDetail::ErrorsOnly);
        assert_eq!(reduced[0].text, "OK: tool output withheld (9 bytes)");
        assert_eq!(reduced[0].arguments.as_deref(), Some(r#"{"text":"hello"}"#));
    }

    #[test]
    fn receive_preserves_assistant_payload_usage_and_tool_call_order() {
        let calls = vec![
            tool_call("call-a", "first", r#"{"n":1}"#),
            tool_call("call-b", "second", r#"{"n":2}"#),
        ];
        let reply = Reply {
            message: Message::assistant_calls(Some("working".into()), calls),
            usage: Usage {
                prompt_tokens: 7,
                completion_tokens: 3,
                ..Usage::default()
            },
        };

        let routed = Harness::receive(reply);

        assert_eq!(routed.text, "working");
        assert_eq!(routed.usage.total(), 10);
        assert_eq!(routed.assistant_message.content.as_deref(), Some("working"));
        assert_eq!(routed.assistant_message.tool_calls.len(), 2);
        assert_eq!(routed.tool_calls[0].id, "call-a");
        assert_eq!(routed.tool_calls[1].id, "call-b");
        assert_eq!(
            routed.tool_calls[1].parsed_arguments().unwrap(),
            json!({"n":2})
        );
    }

    #[test]
    fn receive_represents_a_text_only_reply_without_dispatches() {
        let routed = Harness::receive(Reply {
            message: Message::assistant("the world answers"),
            usage: Usage::default(),
        });

        assert_eq!(routed.text, "the world answers");
        assert!(routed.tool_calls.is_empty());
        assert_eq!(routed.assistant_message.role, crate::model::Role::Assistant);
    }

    #[test]
    fn collect_inbox_renders_progress_and_terminal_messages_for_only_one_agent() {
        let inbox = Inbox::new();
        inbox.publish_status(
            TaskStatusUpdate {
                uid: "task-1".into(),
                session_id: "session".into(),
                agent_id: "agent-a".into(),
                state: TaskState::Running,
                revision: 2,
                note: Some("private progress note".into()),
                result: "private latest output".into(),
                error: Some("private progress error".into()),
            },
            8,
        );
        inbox.publish_terminal(crate::inbox::TaskSnapshot {
            uid: "task-2".into(),
            session_id: "session".into(),
            parent_agent_id: "agent-a".into(),
            kind: TaskKind::Background,
            mode: TaskMode::Linear,
            state: TaskState::Completed,
            revision: 1,
            result: "private terminal payload".into(),
            error: None,
            label: "job".into(),
        });
        inbox.publish_terminal(crate::inbox::TaskSnapshot {
            uid: "task-3".into(),
            session_id: "session".into(),
            parent_agent_id: "agent-b".into(),
            kind: TaskKind::Background,
            mode: TaskMode::Poll,
            state: TaskState::Completed,
            revision: 1,
            result: "belongs elsewhere".into(),
            error: None,
            label: "other job".into(),
        });

        let messages = Harness::collect_inbox(&inbox, "session", "agent-a");

        assert_eq!(messages.len(), 2);
        assert!(messages[0]
            .content
            .as_deref()
            .unwrap()
            .contains("uid=task-1"));
        assert!(messages[0]
            .content
            .as_deref()
            .unwrap()
            .contains("status=running"));
        assert!(!messages[0]
            .content
            .as_deref()
            .unwrap()
            .contains("private progress note"));
        assert!(!messages[0]
            .content
            .as_deref()
            .unwrap()
            .contains("private latest output"));
        assert!(!messages[0]
            .content
            .as_deref()
            .unwrap()
            .contains("private progress error"));
        assert!(messages[1]
            .content
            .as_deref()
            .unwrap()
            .contains("task_uid=task-2"));
        assert!(messages[1]
            .content
            .as_deref()
            .unwrap()
            .contains("status=completed"));
        assert!(!messages[1]
            .content
            .as_deref()
            .unwrap()
            .contains("private terminal payload"));
        assert_eq!(inbox.pending_messages_for("session", "agent-b").len(), 1);
        assert!(Harness::collect_inbox(&inbox, "session", "agent-a").is_empty());
    }

    #[test]
    fn errors_only_does_not_get_background_result_through_system_notice() {
        let inbox = Inbox::new();
        inbox.publish_terminal(crate::inbox::TaskSnapshot {
            uid: "bg-secret".into(),
            session_id: "session".into(),
            parent_agent_id: "agent".into(),
            kind: TaskKind::Background,
            mode: TaskMode::Poll,
            state: TaskState::Failed,
            revision: 1,
            result: "private command output".into(),
            error: Some("private error path".into()),
            label: "private label".into(),
        });

        let messages = Harness::collect_inbox(&inbox, "session", "agent");
        let reduced = crate::tool_detail::sanitize_messages(&messages, ToolDetail::ErrorsOnly);

        assert_eq!(reduced.len(), 1);
        assert_eq!(reduced[0].role, crate::model::Role::System);
        assert!(reduced[0].text().contains("task_uid=bg-secret"));
        assert!(reduced[0].text().contains("status=failed"));
        assert!(!reduced[0].text().contains("private command output"));
        assert!(!reduced[0].text().contains("private error path"));
        assert!(!reduced[0].text().contains("private label"));
    }
}

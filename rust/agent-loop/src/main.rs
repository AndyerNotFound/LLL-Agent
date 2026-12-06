//! Scripted demo for the agent loop.
//!
//! The parent dispatches one background and one foreground sub-agent, lists them through
//! `query_sub_agent`, and reports. Three rules keep the script honest:
//!
//! * sub-agent turns are answered by the *content* of their prompt, not from the parent's
//!   script. A child runs on its own thread, so a positional script would race with the
//!   parent and could hand a parent reply to a child;
//! * the parent answers from its step count, so an inbox delivery that lands early (or
//!   late) cannot exhaust a fixed reply queue;
//! * the model is never asked to guess a sub-agent uid. The listing call takes no uid, and
//!   any later inspection happens host-side through `AgentRuntime::query_subagents`.

use lll_agent_loop::model::{
    FunctionCall, Message, ModelClient, ModelFailure, Reply, ToolCall, Usage,
};
use lll_agent_loop::tools::{
    BackgroundTaskTool, CalculatorTool, ControlSubAgentTool, DispatchSubAgentTool, EchoTool,
    QuerySubAgentTool, QueryTaskTool, WaitTaskTool,
};
use lll_agent_loop::{AgentConfig, AgentRuntime, ToolRegistry};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Step-driven parent turns, rule-driven child turns.
struct DemoModel {
    step: AtomicUsize,
}

impl DemoModel {
    fn new() -> Self {
        Self {
            step: AtomicUsize::new(0),
        }
    }

    /// The supervisor keeps the "delegated sub-agent" marker in every child prompt.
    fn delegated(messages: &[Message]) -> bool {
        messages
            .iter()
            .any(|message| message.text().contains("delegated sub-agent"))
    }
}

impl ModelClient for DemoModel {
    fn complete(
        &self,
        messages: &[Message],
        _tools: &[Value],
        _config: &AgentConfig,
    ) -> Result<Reply, ModelFailure> {
        if Self::delegated(messages) {
            return Ok(reply(Message::assistant(
                "child answer: the plan checks out.",
            )));
        }
        let step = self.step.fetch_add(1, Ordering::AcqRel);
        Ok(reply(match step {
            0 => call(
                "dispatch-1",
                "dispatch_sub_agent",
                // `background` is omitted on purpose: it defaults to true, so the stable
                // uid comes back at once and the answer arrives as one inbox message.
                json!({"task": "summarise the release notes", "name": "helper"}),
            ),
            1 => call(
                "dispatch-2",
                "dispatch_sub_agent",
                // A foreground dispatch waits inside this step, so the demo reaches a
                // settled state without any polling loop.
                json!({"task": "check the numbers", "name": "verifier", "background": false}),
            ),
            2 => call("list-1", "query_sub_agent", json!({})),
            _ => Message::assistant("Both sub-agents are done; reporting."),
        }))
    }
}

fn reply(message: Message) -> Reply {
    Reply {
        message,
        usage: Usage::default(),
    }
}

fn call(id: &str, name: &str, arguments: Value) -> Message {
    Message::assistant_calls(
        Some("working".into()),
        vec![ToolCall {
            id: id.into(),
            kind: "function".into(),
            function: FunctionCall {
                name: name.into(),
                arguments: arguments.to_string(),
            },
        }],
    )
}

fn main() {
    let tools = ToolRegistry::new();
    tools.register(CalculatorTool);
    tools.register(EchoTool);
    // Generic background tasks stay available next to the sub-agent protocol; the two
    // identities are separate, so a task uid is never a sub-agent uid.
    tools.register(BackgroundTaskTool);
    tools.register(QueryTaskTool);
    tools.register(DispatchSubAgentTool);
    tools.register(QuerySubAgentTool);
    tools.register(ControlSubAgentTool);
    tools.register(WaitTaskTool);
    let runtime = AgentRuntime::new(AgentConfig::default(), Arc::new(DemoModel::new()), tools);
    let mut agent = runtime.new_loop("demo", "main", 0, true);
    let result = agent.run(Some("Delegate a small task, then report."));
    println!("status={:?}\n{}", result.status, result.output);

    match runtime.query_subagents("demo", "main", None) {
        Ok(snapshots) => match serde_json::to_string_pretty(&snapshots) {
            Ok(rendered) => println!("sub-agents:\n{rendered}"),
            Err(error) => eprintln!("could not render sub-agents: {error}"),
        },
        Err(error) => eprintln!("could not list sub-agents: {error}"),
    }
    for message in runtime.inbox().drain_messages_for("demo", "main") {
        println!("inbox: {}", message.content);
    }
    if let Some(error) = result.error {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

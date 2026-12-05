use lll_agent_loop::model::{
    FunctionCall, Message, ModelClient, ModelFailure, Reply, ToolCall, Usage,
};
use lll_agent_loop::tools::{
    BackgroundTaskTool, CalculatorTool, EchoTool, QueryTaskTool, SubAgentTool,
};
use lll_agent_loop::{AgentConfig, AgentRuntime, ToolRegistry};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

struct DemoModel(Mutex<VecDeque<Reply>>);
impl ModelClient for DemoModel {
    fn complete(
        &self,
        _messages: &[Message],
        _tools: &[Value],
        _config: &AgentConfig,
    ) -> Result<Reply, ModelFailure> {
        self.0
            .lock()
            .map_err(|_| {
                ModelFailure::new(
                    lll_agent_loop::ModelFailureKind::Fatal,
                    "demo model lock poisoned",
                )
            })?
            .pop_front()
            .ok_or_else(|| {
                ModelFailure::new(
                    lll_agent_loop::ModelFailureKind::Fatal,
                    "demo script exhausted",
                )
            })
    }
}

fn main() {
    let first = Message::assistant_calls(
        Some("I'll calculate that.".into()),
        vec![ToolCall {
            id: "calc-1".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "calc".into(),
                arguments: r#"{"expression":"(1+2)*3/4"}"#.into(),
            },
        }],
    );
    let model = Arc::new(DemoModel(Mutex::new(VecDeque::from(vec![
        Reply {
            message: first,
            usage: Usage::default(),
        },
        Reply {
            message: Message::assistant("The result is 2.25."),
            usage: Usage::default(),
        },
    ]))));
    let tools = ToolRegistry::new();
    tools.register(CalculatorTool);
    tools.register(EchoTool);
    tools.register(QueryTaskTool);
    tools.register(BackgroundTaskTool);
    tools.register(SubAgentTool);
    let runtime = AgentRuntime::new(AgentConfig::default(), model, tools);
    let mut agent = runtime.new_loop("demo", "main", 0, true);
    let result = agent.run(Some("Calculate (1+2)*3/4"));
    println!("status={:?}\n{}", result.status, result.output);
    if let Some(error) = result.error {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

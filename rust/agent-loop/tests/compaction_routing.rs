//! Context compaction driven by provider-reported usage.
//!
//! Every fixture is in memory: a scripted model that reports usage, the echo tool, and a
//! provider document that names the threshold. Each test pins one observable contract,
//! from the `usage` a reply carried to the messages a later request actually sends.

use lll_agent_loop::model::FunctionCall;
use lll_agent_loop::{
    AgentConfig, AgentRuntime, CompactionConfig, Message, ModelClient, ModelFailure,
    ModelFailureKind, ProvidersConfig, Reply, RetainRule, Role, RunStatus, ToolCall, ToolRegistry,
    Usage,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// Replies with a tool call while `tool_steps` remain, then answers without one.
///
/// A tool-free request is the compaction summary, so it is answered from `summary`.
struct ScriptedModel {
    prompts: Mutex<Vec<Vec<Message>>>,
    steps: Mutex<usize>,
    tool_steps: usize,
    prompt_tokens: usize,
    summary: Result<&'static str, ModelFailure>,
}

impl ScriptedModel {
    fn new(tool_steps: usize, prompt_tokens: usize) -> Self {
        Self {
            prompts: Mutex::new(Vec::new()),
            steps: Mutex::new(0),
            tool_steps,
            prompt_tokens,
            summary: Ok("EARLIER-TURNS-SUMMARY"),
        }
    }

    fn prompts(&self) -> Vec<Vec<Message>> {
        self.prompts.lock().unwrap().clone()
    }
}

impl ModelClient for ScriptedModel {
    fn complete(
        &self,
        messages: &[Message],
        tools: &[Value],
        _: &AgentConfig,
    ) -> Result<Reply, ModelFailure> {
        self.prompts.lock().unwrap().push(messages.to_vec());
        if tools.is_empty() {
            let text = self.summary.clone()?;
            return Ok(Reply {
                message: Message::assistant(text),
                usage: Usage::default(),
            });
        }
        let mut steps = self.steps.lock().unwrap();
        *steps += 1;
        let step = *steps;
        let message = if step <= self.tool_steps {
            Message::assistant_calls(
                Some(format!("step {step}")),
                vec![ToolCall {
                    id: format!("call-{step}"),
                    kind: "function".into(),
                    function: FunctionCall {
                        name: "echo".into(),
                        arguments: json!({"text": "payload"}).to_string(),
                    },
                }],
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

fn runtime(model: Arc<ScriptedModel>, threshold: usize, retain: RetainRule) -> AgentRuntime {
    let tools = ToolRegistry::new();
    tools.register(lll_agent_loop::tools::EchoTool);
    let config = AgentConfig {
        max_steps: 8,
        tool_timeout_millis: 0,
        compaction: CompactionConfig {
            threshold_tokens: threshold,
            retain,
            ..CompactionConfig::default()
        },
        ..AgentConfig::default()
    };
    AgentRuntime::new(config, model, tools)
}

fn contents(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .map(|message| message.text().to_string())
        .collect()
}

#[test]
fn usage_over_the_threshold_compacts_after_the_tool_batch_and_the_run_continues() {
    let model = Arc::new(ScriptedModel::new(2, 5_000));
    let runtime = runtime(model.clone(), 1_000, RetainRule::Messages { count: 1 });
    let mut agent = runtime.new_loop("session", "parent", 0, true);
    agent.set_system_prompt("system prompt");

    let result = agent.run(Some("the original instruction"));

    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.output, "finished");
    // Both tool-carrying replies crossed the threshold, so both were followed by a pass.
    assert_eq!(result.compactions.len(), 2);
    assert_eq!(result.compactions[0].prompt_tokens, 5_000);
    assert_eq!(result.compactions[0].threshold_tokens, 1_000);

    // The local transcript keeps everything, including the summarized instruction.
    assert!(contents(&result.messages).contains(&"the original instruction".to_string()));
    assert!(result
        .messages
        .iter()
        .any(|message| message.tool_call_id.as_deref() == Some("call-1")));

    // The next request sends the summary plus the retained tail only.
    let last = model.prompts().last().cloned().expect("a final request");
    assert_eq!(last[0].role, Role::System);
    assert_eq!(last[0].text(), "system prompt");
    assert_eq!(last[1].name.as_deref(), Some("compaction_summary"));
    assert!(last[1].text().contains("EARLIER-TURNS-SUMMARY"));
    assert!(
        !contents(&last).contains(&"the original instruction".to_string()),
        "the compacted turn must not be sent again"
    );
    assert_eq!(
        last.iter()
            .filter(|message| message.name.as_deref() == Some("compaction_summary"))
            .count(),
        1,
        "passes replace the summary instead of stacking it"
    );
    assert!(last
        .iter()
        .any(|message| message.tool_call_id.as_deref() == Some("call-2")));
}

#[test]
fn a_reply_under_the_threshold_sends_the_whole_transcript() {
    let model = Arc::new(ScriptedModel::new(2, 10));
    let runtime = runtime(model.clone(), 1_000, RetainRule::Messages { count: 1 });
    let mut agent = runtime.new_loop("session", "parent", 0, true);
    agent.set_system_prompt("system prompt");

    let result = agent.run(Some("the original instruction"));

    assert_eq!(result.status, RunStatus::Completed);
    assert!(result.compactions.is_empty());
    let last = model.prompts().last().cloned().expect("a final request");
    assert!(contents(&last).contains(&"the original instruction".to_string()));
    assert!(last
        .iter()
        .all(|message| message.name.as_deref() != Some("compaction_summary")));
}

#[test]
fn a_token_retention_rule_keeps_the_newest_messages_within_its_target() {
    let model = Arc::new(ScriptedModel::new(1, 5_000));
    let runtime = runtime(model.clone(), 1_000, RetainRule::Tokens { count: 30 });
    let mut agent = runtime.new_loop("session", "parent", 0, true);
    agent.set_system_prompt("system prompt");

    // A long first turn makes the boundary unambiguous: keeping it would overshoot the
    // target far more than keeping only the last tool exchange.
    let long = "x".repeat(400);
    let result = agent.run(Some(long.as_str()));

    assert_eq!(result.status, RunStatus::Completed);
    let report = result
        .compactions
        .first()
        .expect("the threshold crossing compacts");
    assert_eq!(report.retain, RetainRule::Tokens { count: 30 });
    assert_eq!(report.summarized_messages, 1);
    // A token rule may exceed its target, but it always keeps the newest exchange.
    assert_eq!(report.retained_messages, 2);
    let last = model.prompts().last().cloned().expect("a final request");
    assert_eq!(last[1].name.as_deref(), Some("compaction_summary"));
    assert!(last
        .iter()
        .any(|message| message.tool_call_id.as_deref() == Some("call-1")));
}

#[test]
fn a_disabled_rule_never_compacts() {
    let model = Arc::new(ScriptedModel::new(2, 5_000));
    let runtime = runtime(model.clone(), 0, RetainRule::Messages { count: 1 });
    let mut agent = runtime.new_loop("session", "parent", 0, true);

    let result = agent.run(Some("work"));

    assert_eq!(result.status, RunStatus::Completed);
    assert!(result.compactions.is_empty());
    assert!(model.prompts().iter().all(|prompt| prompt
        .iter()
        .all(|message| message.name.as_deref() != Some("compaction_summary"))));
}

#[test]
fn a_failed_summary_keeps_the_transcript_and_lets_the_run_finish() {
    let mut model = ScriptedModel::new(1, 5_000);
    model.summary = Err(ModelFailure::new(
        ModelFailureKind::RateLimit,
        "upstream detail that must never reach the caller",
    ));
    let model = Arc::new(model);
    let runtime = runtime(model.clone(), 1_000, RetainRule::Messages { count: 1 });
    let mut agent = runtime.new_loop("session", "parent", 0, true);

    let result = agent.run(Some("work"));

    assert_eq!(result.status, RunStatus::Completed);
    assert!(result.compactions.is_empty());
    assert!(agent.compaction().is_none());
    assert!(result
        .messages
        .iter()
        .any(|message| message.tool_call_id.as_deref() == Some("call-1")));
    let text = format!("{:?} {:?}", result.error, result.output);
    assert!(!text.contains("upstream detail"));
}

#[test]
fn a_provider_document_supplies_the_threshold_for_its_route() {
    let settings: ProvidersConfig = serde_json::from_value(json!({
        "default_route": "primary",
        "providers": [{
            "id": "local",
            "protocol": "openai_chat",
            "base_url": "https://example.invalid/v1",
            "keys": [{"id": "key", "secret": {"source": "none"}}]
        }],
        "routes": {
            "primary": {"candidates": [{"provider": "local", "model": "upstream-model"}]}
        },
        "compaction": {
            "threshold_tokens": 900,
            "retain": {"mode": "messages", "count": 3},
            "models": {"upstream-model": {"threshold_tokens": 1_200}}
        }
    }))
    .expect("a valid provider document");
    settings.validate().expect("the compaction block validates");

    let agent = lll_agent_loop::GenericAgent::builder(AgentConfig::default())
        .providers(settings)
        .session("session")
        .agent("main")
        .build()
        .expect("the provider agent builds");
    let config = agent.runtime().config();

    // A route name selects the route-level rule; an upstream model wins over it.
    let by_route = config
        .compaction
        .policy_for(Some("primary"), Some("another-model"))
        .expect("the route rule applies");
    assert_eq!(by_route.threshold_tokens, 900);
    assert_eq!(by_route.retain, RetainRule::Messages { count: 3 });
    let by_model = config
        .compaction
        .policy_for(Some("primary"), Some("upstream-model"))
        .expect("the model rule applies");
    assert_eq!(by_model.threshold_tokens, 1_200);
}

#[test]
fn an_invalid_compaction_block_fails_validation_without_echoing_it() {
    let settings: ProvidersConfig = serde_json::from_value(json!({
        "default_route": "primary",
        "providers": [{
            "id": "local",
            "protocol": "openai_chat",
            "base_url": "https://example.invalid/v1",
            "keys": [{"id": "key", "secret": {"source": "none"}}]
        }],
        "routes": {
            "primary": {"candidates": [{"provider": "local", "model": "m"}]}
        },
        "compaction": {"retain": {"mode": "messages", "count": 0}}
    }))
    .expect("the document parses");

    let error = settings
        .validate()
        .expect_err("a zero retain count is invalid");
    let text = error.to_string();
    assert!(text.contains("compaction"));
    assert!(!text.contains("count"));
}

//! One assembly path for interactive runs and the long-lived daemon root.
use super::args::AgentSource;
use super::settings::Settings;
use lll_agent_loop::agent::GenericAgent;
use lll_agent_loop::openai::OpenAiCompatibleClient;
use lll_agent_loop::providers::store;
use lll_agent_loop::tools::{
    CalculatorTool, ControlSubAgentTool, EchoTool, QuerySubAgentTool, SubAgentTool,
};
use lll_agent_loop::{AgentConfig, ToolRegistry};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub(super) const SESSION: &str = "cli";
pub(super) const ROOT: &str = "main";

pub(super) struct ReadyAgent {
    pub(super) agent: GenericAgent,
    pub(super) max_prompt_bytes: usize,
}

fn tools() -> ToolRegistry {
    let tools = ToolRegistry::new();
    tools.register(CalculatorTool);
    tools.register(EchoTool);
    tools.register(SubAgentTool);
    tools.register(QuerySubAgentTool);
    tools.register(ControlSubAgentTool);
    tools
}

pub(super) fn build(source: &AgentSource) -> Result<ReadyAgent, String> {
    if let Some(path) = source.providers.as_deref() {
        if source.buffered_request {
            return Err("--buffered-request only applies to --config".into());
        }
        let (providers, _document) = store::load_config(path)
            .map_err(|_| "could not load a valid provider configuration")?;
        let max_prompt_bytes = providers.network.limits.max_request_bytes;
        let config = AgentConfig {
            subagent_model_selection: true,
            subagent_tool_approval: true,
            ..AgentConfig::default()
        };
        let agent = GenericAgent::builder(config)
            .providers(providers)
            .base_dir(path.parent().unwrap_or_else(|| Path::new(".")))
            .tools(tools())
            .session(SESSION)
            .agent(ROOT)
            .build()
            .map_err(|_| "could not initialize the provider agent")?;
        return Ok(ReadyAgent {
            agent,
            max_prompt_bytes,
        });
    }
    let path = source
        .config
        .as_deref()
        .ok_or("--config or --providers is required")?;
    // Never propagate provider, URL, config, or model diagnostics into generic errors.
    let settings =
        Settings::load(path).map_err(|_| "could not load a valid endpoint configuration")?;
    let max_prompt_bytes = settings.network.limits.max_request_bytes;
    let model = OpenAiCompatibleClient::new(
        &settings.base_url,
        settings.api_key()?,
        Some(settings.model.clone()),
        Duration::from_millis(settings.network.limits.request_timeout_millis),
    )
    .map_err(|_| "could not initialize the endpoint model")?
    .with_streaming_request(settings.stream_request && !source.buffered_request)
    .with_streaming_response(settings.stream_response);
    let config = AgentConfig {
        network: settings.network,
        model: settings.model,
        self_optimization: settings.self_optimization,
        subagent_model_selection: false,
        subagent_tool_approval: true,
        ..AgentConfig::default()
    };
    let agent = GenericAgent::builder(config)
        .model(Arc::new(model))
        .tools(tools())
        .session(SESSION)
        .agent(ROOT)
        .build()
        .map_err(|_| "could not initialize the endpoint agent")?;
    Ok(ReadyAgent {
        agent,
        max_prompt_bytes,
    })
}

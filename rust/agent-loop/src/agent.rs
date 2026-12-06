//! Generic agent assembly.
//!
//! One foreground agent is built from the five stages the host configures
//! separately:
//!
//! ```text
//! user input
//!   -> ProviderRouter        route, credential and protocol selection
//!   -> NetworkClient         host-owned transport and egress policy
//!   -> Harness               normalized reply -> tool calls / assistant text
//!   -> ToolLoop + ToolRegistry
//!   -> Inbox                 harvested takes and background task traffic
//! ```
//!
//! The stages stay independent: this type only wires them together and owns the
//! resulting [`AgentRuntime`] and [`AgentLoop`]. A host that needs a different
//! transport or model adapter can bypass the router with
//! [`GenericAgentBuilder::model`] while keeping the rest of the pipeline.
//!
//! Foreground output is harvested into the inbox as [`Take`]s; `RunResult` stays a
//! summary for callers that only need the final text. Task and feedback traffic
//! continues to flow through the same inbox without being mixed with takes.

use crate::agent_loop::{AgentLoop, AgentRuntime, RunResult};
use crate::config::AgentConfig;
use crate::inbox::{Inbox, Take};
use crate::mcp::McpConfig;
use crate::model::ModelClient;
use crate::providers::{ProviderRouter, ProvidersConfig};
use crate::task_list::TaskListStore;
use crate::tool::{AutoApprove, Tool, ToolRegistry};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

/// The stages this module wires together, in order.
pub const PIPELINE: &str =
    "user input -> provider routing -> network -> harness -> tool approval -> outbox -> tools -> inbox";

/// A foreground agent with its runtime and conversation state.
pub struct GenericAgent {
    // Drop this guard before releasing runtime handles retained by workers.
    _mcp_lifetime: crate::mcp::Lifetime,
    runtime: AgentRuntime,
    agent: AgentLoop,
}

/// Builder for [`GenericAgent`].
///
/// Provide either a [`ProvidersConfig`] (the normal path: routing, credentials and
/// network identities come from it) or an already constructed [`ModelClient`]
/// (tests, embedded hosts, or a transport the router cannot describe).
pub struct GenericAgentBuilder {
    config: AgentConfig,
    providers: Option<ProvidersConfig>,
    model: Option<Arc<dyn ModelClient>>,
    tools: ToolRegistry,
    mcp: McpConfig,
    approval_handler: Option<Arc<dyn crate::tool::ApprovalHandler>>,
    system_prompt: Option<String>,
    session_id: String,
    agent_id: String,
    base_dir: PathBuf,
    route: Option<String>,
    task_lists: Option<TaskListStore>,
    task_list_state_dir: Option<PathBuf>,
    conversation_id: Option<String>,
    workspace: Option<Arc<crate::workspace::Workspace>>,
}

impl GenericAgent {
    pub fn builder(config: AgentConfig) -> GenericAgentBuilder {
        GenericAgentBuilder {
            config,
            providers: None,
            model: None,
            tools: ToolRegistry::new(),
            mcp: McpConfig::default(),
            approval_handler: None,
            system_prompt: None,
            session_id: "default".into(),
            agent_id: "main".into(),
            base_dir: PathBuf::from("."),
            route: None,
            task_lists: None,
            task_list_state_dir: None,
            conversation_id: None,
            workspace: None,
        }
    }

    /// Add one user message and run until the agent stops.
    pub fn run(&mut self, input: &str) -> RunResult {
        self.agent.run(Some(input))
    }

    /// Run queued work without adding a user message.
    pub fn resume(&mut self) -> RunResult {
        self.agent.run(None)
    }

    /// Run while painting foreground text. Deltas are display-only; the
    /// transcript is committed only from the validated reply.
    pub fn run_with_deltas(
        &mut self,
        input: &str,
        on_delta: &mut dyn FnMut(&str) -> io::Result<()>,
    ) -> RunResult {
        self.agent.run_with_deltas(Some(input), on_delta)
    }

    pub fn runtime(&self) -> &AgentRuntime {
        &self.runtime
    }

    pub fn agent(&self) -> &AgentLoop {
        &self.agent
    }

    pub fn agent_mut(&mut self) -> &mut AgentLoop {
        &mut self.agent
    }

    pub fn inbox(&self) -> &Inbox {
        self.runtime.inbox()
    }

    /// Consume the takes produced by this agent's foreground runs.
    pub fn drain_takes(&self) -> Vec<Take> {
        self.inbox()
            .drain_takes_for(self.agent.session_id(), self.agent.agent_id())
    }

    pub fn set_system_prompt(&mut self, prompt: impl Into<String>) {
        self.agent.set_system_prompt(prompt);
    }

    pub fn abort(&self) {
        self.agent.abort();
    }
}

impl GenericAgentBuilder {
    /// Use the provider router: configuration supplies routes, credentials and
    /// the per-provider network modules.
    pub fn providers(mut self, config: ProvidersConfig) -> Self {
        self.providers = Some(config);
        self
    }

    /// Use an explicit model adapter instead of the router.
    pub fn model(mut self, model: Arc<dyn ModelClient>) -> Self {
        self.model = Some(model);
        self
    }

    pub fn tools(mut self, tools: ToolRegistry) -> Self {
        self.tools = tools;
        self
    }

    /// Connect explicitly configured MCP servers and register their tool adapters.
    pub fn mcp(mut self, config: McpConfig) -> Self {
        self.mcp = config;
        self
    }

    pub fn register<T: Tool + 'static>(self, tool: T) -> Self {
        self.tools.register(tool);
        self
    }

    pub fn system_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.system_prompt = Some(prompt.into());
        self
    }

    /// Install the host's approval policy instead of the default AutoApprove.
    pub fn approval_handler(mut self, handler: Arc<dyn crate::tool::ApprovalHandler>) -> Self {
        self.approval_handler = Some(handler);
        self
    }

    pub fn session(mut self, id: impl Into<String>) -> Self {
        self.session_id = id.into();
        self
    }

    pub fn agent(mut self, id: impl Into<String>) -> Self {
        self.agent_id = id.into();
        self
    }

    /// Directory used to resolve file-backed credentials in a provider config.
    pub fn base_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.base_dir = path.into();
        self
    }

    /// Explicit route name. Without it, a configured route matching
    /// `AgentConfig::model` is kept; otherwise the provider config's
    /// `default_route` is used.
    pub fn route(mut self, name: impl Into<String>) -> Self {
        self.route = Some(name.into());
        self
    }

    /// Install an explicit task-list store. Mutually exclusive with
    /// [`Self::task_list_state_dir`].
    pub fn task_lists(mut self, store: TaskListStore) -> Self {
        self.task_lists = Some(store);
        self
    }

    /// Persist this agent's task lists under `path`. The store is opened during
    /// [`Self::build`], so an unsafe or unreadable directory fails assembly.
    pub fn task_list_state_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.task_list_state_dir = Some(path.into());
        self
    }

    /// Opaque conversation slot for the root agent's task list. Sub-agents use their
    /// stable agent UID automatically.
    pub fn conversation(mut self, id: impl Into<String>) -> Self {
        self.conversation_id = Some(id.into());
        self
    }

    /// Install an already opened workspace. Its five tools are registered on top of
    /// whatever the caller supplied, and every sub-agent inherits them because a
    /// child's allowlist is a subset of the parent's registered tools.
    ///
    /// Prefer [`Self::workspace_config`] when the host has not decided whether the
    /// workspace is confined; that method also folds in the live strict mode.
    pub fn workspace(mut self, workspace: Arc<crate::workspace::Workspace>) -> Self {
        self.workspace = Some(workspace);
        self
    }

    /// Open the configured workspace during [`Self::build`].
    ///
    /// `strict` is the host's live strict security mode. A root that is set always
    /// opens; a missing root leaves the tool list untouched, which is what every
    /// pre-existing embedding expects.
    pub fn workspace_config(
        mut self,
        config: crate::workspace::WorkspaceConfig,
        strict: bool,
    ) -> Self {
        self.config.workspace = config;
        self.config.workspace.strict |= strict;
        self
    }

    pub fn build(mut self) -> Result<GenericAgent, String> {
        if self.session_id.trim().is_empty() {
            return Err("session id must be nonempty".into());
        }
        if self.agent_id.trim().is_empty() {
            return Err("agent id must be nonempty".into());
        }
        let model = match (self.model.take(), self.providers.take()) {
            (Some(model), _) => model,
            (None, Some(providers)) => {
                let route = self
                    .route
                    .take()
                    .filter(|name| providers.routes.contains_key(name))
                    .or_else(|| {
                        providers
                            .routes
                            .contains_key(&self.config.model)
                            .then(|| self.config.model.clone())
                    })
                    .unwrap_or_else(|| providers.default_route.clone());
                if !providers.routes.contains_key(&route) {
                    return Err("provider config has no matching route".into());
                }
                let router = ProviderRouter::new(providers, &self.base_dir)
                    .map_err(|error| error.to_string())?;
                self.config.model = route;
                router
                    .apply_network(&mut self.config)
                    .map_err(|error| error.to_string())?;
                Arc::new(router)
            }
            (None, None) => {
                return Err("generic agent needs a provider config or an explicit model".into())
            }
        };
        if !self.mcp.servers.is_empty() {
            self.mcp.prepare_network(&mut self.config.network)?;
        }
        // The workspace opens before the runtime exists, so a bad root or a malformed
        // rule fails assembly instead of the first tool call. A host that installed an
        // already opened workspace keeps it.
        let workspace = match self.workspace.take() {
            Some(workspace) => Some(workspace),
            None if self.config.workspace.root.is_some() => Some(
                crate::workspace::Workspace::open(
                    self.config.workspace.clone(),
                    self.config.workspace.strict,
                )
                .map_err(|error| error.to_string())?,
            ),
            None => None,
        };
        if let Some(workspace) = &workspace {
            crate::tools::register_workspace(workspace.clone(), &self.tools);
        }
        let task_lists = match (self.task_lists.take(), self.task_list_state_dir.take()) {
            (Some(store), None) => store,
            (None, Some(path)) => TaskListStore::open(path)
                .map_err(|_| "could not open the task list state".to_string())?,
            (None, None) => TaskListStore::memory(),
            (Some(_), Some(_)) => {
                return Err("task list store and state dir are mutually exclusive".into())
            }
        };
        let conversation = self
            .conversation_id
            .take()
            .unwrap_or_else(|| self.agent_id.clone());
        if conversation.trim().is_empty()
            || conversation.len() > 256
            || conversation.chars().any(char::is_control)
        {
            return Err("conversation must be nonempty and at most 256 bytes".into());
        }
        let approval: Arc<dyn crate::tool::ApprovalHandler> = self
            .approval_handler
            .take()
            .unwrap_or_else(|| Arc::new(AutoApprove));
        let runtime = AgentRuntime::with_components_and_task_lists(
            self.config,
            model,
            self.tools,
            crate::task::TaskStore::new(),
            Inbox::new(),
            approval,
            task_lists,
        );
        runtime.register_conversation(&self.session_id, &self.agent_id, &conversation)?;
        let mcp_lifetime = crate::mcp::install(&runtime, self.mcp)?;
        let mut agent = runtime.new_loop(self.session_id, self.agent_id, 0, true);
        if let Some(prompt) = self.system_prompt {
            agent.set_system_prompt(prompt);
        }
        Ok(GenericAgent {
            _mcp_lifetime: mcp_lifetime,
            runtime,
            agent,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_loop::RunStatus;
    use crate::inbox::{TakeKind, TakeOutcome};
    use crate::model::{
        FunctionCall, Message, ModelCompletion, ModelContext, ModelFailure, ModelFailureKind,
        Reply, ToolCall, Usage,
    };
    use crate::tools::EchoTool;
    use serde_json::{json, Value};
    use std::collections::VecDeque;
    use std::sync::Mutex;

    struct Scripted(Mutex<VecDeque<Reply>>);

    impl ModelClient for Scripted {
        fn complete(
            &self,
            _: &[Message],
            _: &[Value],
            _: &AgentConfig,
        ) -> Result<Reply, ModelFailure> {
            self.0
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| ModelFailure::new(ModelFailureKind::Fatal, "no scripted reply"))
        }

        fn complete_with_context(
            &self,
            messages: &[Message],
            tools: &[Value],
            config: &AgentConfig,
            _: &ModelContext<'_>,
        ) -> Result<ModelCompletion, ModelFailure> {
            self.complete(messages, tools, config)
                .map(|reply| ModelCompletion::new(reply, 0))
        }
    }

    fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            kind: "function".into(),
            function: FunctionCall {
                name: name.into(),
                arguments: arguments.into(),
            },
        }
    }

    fn scripted(replies: Vec<Reply>) -> Arc<dyn ModelClient> {
        Arc::new(Scripted(Mutex::new(VecDeque::from(replies))))
    }

    #[test]
    fn pipeline_runs_model_tools_and_harvests_takes_in_order() {
        let model = scripted(vec![
            Reply {
                message: Message::assistant_calls(
                    None,
                    vec![call("echo-1", "echo", r#"{"text":"world"}"#)],
                ),
                usage: Usage {
                    prompt_tokens: 4,
                    completion_tokens: 1,
                    ..Usage::default()
                },
            },
            Reply {
                message: Message::assistant("world observed"),
                usage: Usage {
                    prompt_tokens: 6,
                    completion_tokens: 2,
                    ..Usage::default()
                },
            },
        ]);
        let mut agent = GenericAgent::builder(AgentConfig::default())
            .model(model)
            .register(EchoTool)
            .session("session")
            .agent("main")
            .system_prompt("test")
            .build()
            .unwrap();

        let result = agent.run("use the echo tool");

        assert_eq!(result.status, RunStatus::Completed);
        assert_eq!(result.output, "world observed");
        assert_eq!(result.steps, 2);

        let takes = agent.drain_takes();
        let kinds: Vec<_> = takes.iter().map(|take| take.kind).collect();
        assert_eq!(
            kinds,
            vec![TakeKind::ToolResult, TakeKind::Speech, TakeKind::Terminal]
        );
        assert!(takes[0].text.contains("OK: world"));
        assert_eq!(takes[0].tool.as_deref(), Some("echo"));
        assert_eq!(takes[1].text, "world observed");
        assert_eq!(takes[1].usage.total(), 8);
        assert_eq!(takes[2].outcome, Some(TakeOutcome::Completed));
        assert_eq!(takes[2].text, "world observed");
        assert!(agent.inbox().drain_messages().is_empty());
        assert!(agent.drain_takes().is_empty());
    }

    #[test]
    fn text_only_reply_is_one_speech_take_and_one_terminal_take() {
        let model = scripted(vec![Reply {
            message: Message::assistant("done"),
            usage: Usage::default(),
        }]);
        let mut agent = GenericAgent::builder(AgentConfig::default())
            .model(model)
            .build()
            .unwrap();

        assert_eq!(agent.run("hello").status, RunStatus::Completed);

        let takes = agent.drain_takes();
        assert_eq!(takes.len(), 2);
        assert_eq!(takes[0].kind, TakeKind::Speech);
        assert_eq!(takes[1].kind, TakeKind::Terminal);
        assert_eq!(takes[1].outcome, Some(TakeOutcome::Completed));
    }

    #[test]
    fn provider_config_builds_a_router_and_selects_the_default_route() {
        let settings: ProvidersConfig = serde_json::from_value(json!({
            "default_route": "primary",
            "providers": [{
                "id": "local",
                "protocol": "openai_chat",
                "base_url": "https://example.invalid/v1",
                "keys": [{"id": "key", "secret": {"source": "none"}}]
            }],
            "routes": {
                "primary": {
                    "candidates": [{"provider": "local", "model": "test-model"}]
                }
            }
        }))
        .unwrap();

        let agent = GenericAgent::builder(AgentConfig::default())
            .providers(settings)
            .session("session")
            .agent("main")
            .build()
            .unwrap();

        assert_eq!(agent.runtime().config().model, "primary");
        assert_eq!(
            agent.runtime().config().network.modules["provider.0.0"].kind,
            crate::network::ModuleKind::Agent
        );
        assert_eq!(
            agent.runtime().config().network.modules["provider.0.0"]
                .retry
                .max_retries,
            0
        );
    }

    #[test]
    fn builder_rejects_an_empty_identity_and_a_missing_route() {
        let empty = GenericAgent::builder(AgentConfig::default())
            .model(scripted(vec![]))
            .session(" ")
            .build();
        assert!(empty.is_err());

        let settings: ProvidersConfig = serde_json::from_value(json!({
            "default_route": "missing",
            "providers": [],
            "routes": {}
        }))
        .unwrap();
        let missing = GenericAgent::builder(AgentConfig::default())
            .providers(settings)
            .build();
        assert!(missing.is_err());
    }

    #[test]
    fn explicit_model_keeps_streaming_events_out_of_the_transcript() {
        let model = scripted(vec![Reply {
            message: Message::assistant("streamed"),
            usage: Usage::default(),
        }]);
        let mut agent = GenericAgent::builder(AgentConfig::default())
            .model(model)
            .build()
            .unwrap();
        let mut painted = String::new();

        let result = agent.run_with_deltas("hello", &mut |text| {
            painted.push_str(text);
            Ok(())
        });

        assert_eq!(result.status, RunStatus::Completed);
        assert_eq!(painted, "streamed");
        assert_eq!(result.messages.last().unwrap().text(), "streamed");
    }
}

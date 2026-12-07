//! One assembly path for interactive runs and the long-lived daemon root.
use super::args::AgentSource;
use super::settings::Settings;
use lll_agent_loop::agent::GenericAgent;
use lll_agent_loop::mcp::McpConfig;
use lll_agent_loop::openai::OpenAiCompatibleClient;
use lll_agent_loop::providers::store;
use lll_agent_loop::tools::{
    CalculatorTool, ControlSubAgentTool, EchoTool, QuerySubAgentTool, QueryTaskTool, SubAgentTool,
    UpdateTaskListTool, WaitTaskTool,
};
use lll_agent_loop::workspace::{CommandRule, Workspace, WorkspaceConfig};
use lll_agent_loop::{task_list, AgentConfig, ToolRegistry};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub(super) const SESSION: &str = "cli";
pub(super) const ROOT: &str = "main";
pub(super) const CONVERSATION: &str = "cli/main";

pub(super) struct ReadyAgent {
    pub(super) agent: GenericAgent,
    pub(super) max_prompt_bytes: usize,
    pub(super) conversation: String,
    /// The workspace this run registered tools for.
    ///
    /// Kept so an interactive session can report its base, index it for `@`
    /// references, and swap it for another one without asking the registry what
    /// it holds.
    pub(super) workspace: Option<Arc<Workspace>>,
    /// Base URL of the single-endpoint mode, for `/settings`.
    pub(super) endpoint: Option<String>,
    /// Streaming flags of the single-endpoint mode, for `/settings`.
    pub(super) streaming: Option<(bool, bool)>,
}

/// Endpoint tools for both endpoint modes.
///
/// `query_task` is the read side of background work, so it is registered only when MCP
/// can dispatch background calls. Without `--mcp-config` the CLI keeps the tool list it
/// has always had.
fn cli_tools(mcp: bool) -> ToolRegistry {
    let tools = ToolRegistry::new();
    tools.register(CalculatorTool);
    tools.register(EchoTool);
    tools.register(SubAgentTool);
    tools.register(QuerySubAgentTool);
    tools.register(ControlSubAgentTool);
    tools.register(WaitTaskTool);
    tools.register(UpdateTaskListTool);
    if mcp {
        tools.register(QueryTaskTool);
    }
    tools
}

/// Load the optional MCP document before any endpoint or MCP socket is opened.
///
/// The path is made absolute first so the directory recorded for a relative stdio
/// `cwd` is a real path even when the operator passes a bare file name.
fn load_mcp(source: &AgentSource) -> Result<Option<McpConfig>, String> {
    let Some(path) = source.mcp_config.as_deref() else {
        return Ok(None);
    };
    let path =
        std::path::absolute(path).map_err(|_| "could not resolve the MCP configuration path")?;
    let config = McpConfig::load(&path).map_err(|_| "could not load a valid MCP configuration")?;
    Ok(Some(config))
}

/// Assemble the workspace for this run.
///
/// `--no-workspace` leaves the five workspace tools unregistered, which is the only
/// way to get the pre-existing tool list back. Otherwise `--workspace` names the
/// root, and without it the document's own `workspace.root` is used, falling back
/// to the working directory. Strict security mode is folded in, so a strict run is
/// always masked and offline even when the document relaxed those two fields.
///
/// `--deny-command` and `--allow-network` are appended to the document's rules, so
/// a flag can only tighten or extend what the file already declared.
pub(super) fn open_workspace(
    source: &AgentSource,
    strict: bool,
    base: WorkspaceConfig,
) -> Result<Option<Arc<Workspace>>, String> {
    let root = match &source.workspace {
        Some(None) => return Ok(None),
        Some(Some(path)) => path.clone(),
        None => match base.root.clone() {
            Some(root) => root,
            None => {
                std::env::current_dir().map_err(|_| "could not resolve the working directory")?
            }
        },
    };
    let mut deny = base.deny.clone();
    deny.extend(
        source
            .deny_commands
            .iter()
            .map(|text| CommandRule::Contains {
                text: text.clone(),
                reason: Some("blocked by --deny-command".into()),
            }),
    );
    let mut allow_network = base.allow_network_programs.clone();
    allow_network.extend(source.allow_network.iter().cloned());
    let config = WorkspaceConfig {
        root: Some(root),
        strict: base.strict || strict,
        allow_network_programs: allow_network,
        deny,
        ..base
    };
    let workspace =
        Workspace::open(config, strict).map_err(|_| "could not open the workspace root")?;
    Ok(Some(workspace))
}

/// Assemble the root agent used by a one-shot run and by the daemon.
///
/// An absent MCP document is the empty configuration, so both endpoint paths attach MCP
/// unconditionally and there is no second code path for the MCP-free case.
pub(super) fn build(source: &AgentSource) -> Result<ReadyAgent, String> {
    build_with(source, None)
}

/// Assemble the root agent with an optional approval policy.
///
/// `GenericAgent` installs its approval handler during construction and has no
/// way to replace it later, so an interactive session has to pass its handler
/// here. A `None` keeps the historical `AutoApprove`, which is what the one-shot
/// and daemon paths want: they have no terminal to ask.
pub(super) fn build_with(
    source: &AgentSource,
    approval: Option<Arc<dyn lll_agent_loop::tool::ApprovalHandler>>,
) -> Result<ReadyAgent, String> {
    let mcp_config = load_mcp(source)?;
    let tools = cli_tools(mcp_config.is_some());
    let mcp = mcp_config.unwrap_or_default();
    let state_dir = match source.state_dir.clone() {
        Some(path) => path,
        None => task_list::default_state_dir()?,
    };
    let conversation = source
        .conversation
        .clone()
        .ok_or("conversation is not set for this run")?;
    if let Some(path) = source.providers.as_deref() {
        if source.buffered_request {
            return Err("--buffered-request only applies to --config".into());
        }
        let (providers, _document) = store::load_config(path)
            .map_err(|_| "could not load a valid provider configuration")?;
        let max_prompt_bytes = providers.network.limits.max_request_bytes;
        let workspace = open_workspace(
            source,
            providers.network.strict_security,
            WorkspaceConfig::default(),
        )?;
        let config = AgentConfig {
            subagent_model_selection: true,
            subagent_tool_approval: true,
            ..AgentConfig::default()
        };
        let mut builder = GenericAgent::builder(config)
            .providers(providers)
            .base_dir(path.parent().unwrap_or_else(|| Path::new(".")))
            .tools(tools)
            .session(SESSION)
            .agent(ROOT)
            .mcp(mcp)
            .task_list_state_dir(state_dir)
            .conversation(conversation.clone());
        // Cloned before the move so the caller keeps a handle to the same
        // workspace the tools were registered against.
        let workspace_handle = workspace.clone();
        if let Some(workspace) = workspace {
            builder = builder.workspace(workspace);
        }
        if let Some(approval) = approval.clone() {
            builder = builder.approval_handler(approval);
        }
        let agent = builder
            .build()
            .map_err(|_| "could not initialize the provider agent")?;
        return Ok(ReadyAgent {
            agent,
            max_prompt_bytes,
            conversation,
            workspace: workspace_handle,
            endpoint: None,
            streaming: None,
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
    let workspace = open_workspace(
        source,
        settings.network.strict_security,
        settings.workspace.clone(),
    )?;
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
        compaction: settings.compaction,
        subagent_model_selection: false,
        subagent_tool_approval: true,
        ..AgentConfig::default()
    };
    let mut builder = GenericAgent::builder(config)
        .model(Arc::new(model))
        .tools(tools)
        .session(SESSION)
        .agent(ROOT)
        .mcp(mcp)
        .task_list_state_dir(state_dir)
        .conversation(conversation.clone());
    let workspace_handle = workspace.clone();
    if let Some(workspace) = workspace {
        builder = builder.workspace(workspace);
    }
    let endpoint = Some(settings.base_url.clone());
    let streaming = Some((
        settings.stream_request && !source.buffered_request,
        settings.stream_response,
    ));
    if let Some(approval) = approval {
        builder = builder.approval_handler(approval);
    }
    let agent = builder
        .build()
        .map_err(|_| "could not initialize the endpoint agent")?;
    Ok(ReadyAgent {
        agent,
        max_prompt_bytes,
        conversation,
        workspace: workspace_handle,
        endpoint,
        streaming,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn source(mcp_config: Option<PathBuf>) -> AgentSource {
        AgentSource {
            config: None,
            providers: None,
            mcp_config,
            buffered_request: false,
            state_dir: None,
            conversation: None,
            workspace: Some(None),
            allow_network: Vec::new(),
            deny_commands: Vec::new(),
        }
    }

    #[test]
    fn a_workspace_registers_the_five_tools_and_no_workspace_leaves_them_out() {
        let root = std::env::temp_dir().join(format!(
            "lll-agent-workspace-test-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        fs::create_dir_all(&root).expect("create root");
        let mut source = source(None);
        source.workspace = Some(Some(root.clone()));
        let workspace = open_workspace(&source, true, WorkspaceConfig::default())
            .expect("open")
            .expect("a root opens a workspace");
        let tools = cli_tools(false);
        lll_agent_loop::tools::register_workspace(workspace, &tools);
        let names = tools.names();
        for name in [
            "read_file",
            "write_file",
            "apply_patch",
            "run_command",
            "workspace_map",
        ] {
            assert!(names.iter().any(|tool| tool == name), "missing {name}");
        }

        source.workspace = Some(None);
        assert!(open_workspace(&source, true, WorkspaceConfig::default())
            .expect("open")
            .is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn deny_commands_become_contains_rules_without_echoing_them() {
        let root = std::env::temp_dir().join(format!(
            "lll-agent-workspace-deny-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        fs::create_dir_all(&root).expect("create root");
        let mut source = source(None);
        source.workspace = Some(Some(root.clone()));
        source.deny_commands = vec!["rm -rf".into()];
        let workspace = open_workspace(&source, false, WorkspaceConfig::default())
            .expect("open")
            .expect("root");
        let error = workspace
            .run(
                &lll_agent_loop::workspace::CommandRequest {
                    program: "sh".into(),
                    args: vec!["-c".into(), "rm -rf /".into()],
                    ..Default::default()
                },
                None,
            )
            .unwrap_err();
        assert!(error.to_string().contains("--deny-command"), "{error}");
        assert!(!error.to_string().contains("rm -rf /"), "{error}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn mcp_adds_the_background_query_tool_without_dropping_any_other() {
        let plain = cli_tools(false).names();
        let has = |name: &str| plain.iter().any(|tool| tool.as_str() == name);
        // The MCP-free CLI has never exposed query_task; keep that contract.
        assert!(!has("query_task"));
        for name in [
            "calc",
            "echo",
            "dispatch_sub_agent",
            "query_sub_agent",
            "control_sub_agent",
            "update_task_list",
        ] {
            assert!(has(name), "missing {name}");
        }

        let enabled = cli_tools(true).names();
        assert!(enabled.iter().any(|tool| tool.as_str() == "query_task"));
        for name in plain {
            assert!(enabled.contains(&name), "mcp dropped {name}");
        }
    }

    #[test]
    fn an_absent_document_is_never_read() {
        assert!(load_mcp(&source(None)).unwrap().is_none());
    }

    #[test]
    fn a_rejected_document_reports_no_path_and_no_diagnostics() {
        let path = std::env::temp_dir().join(format!(
            "lll-agent-mcp-test-{}-{:016x}.json",
            std::process::id(),
            fastrand::u64(..)
        ));
        fs::write(&path, b"{\"servers\":\"not a map\"}").expect("write test document");
        let error = match load_mcp(&source(Some(path.clone()))) {
            Ok(_) => panic!("an invalid MCP document was accepted"),
            Err(error) => error,
        };
        let _ = fs::remove_file(&path);
        assert_eq!(error, "could not load a valid MCP configuration");
        assert!(!error.contains("lll-agent-mcp-test"));
    }
}

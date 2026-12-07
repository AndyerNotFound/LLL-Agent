mod subagent;
mod task;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::PathBuf;

use lll_agent_loop::subagent::{ControlRequest, DispatchRequest};
use lll_agent_loop::task_list::TaskStatus;

pub(super) const HELP: &str = "\
Usage: lll-agent --config PATH [--buffered-request] [--state-dir PATH] [--conversation ID] [--workspace PATH|--no-workspace] [PROMPT]
       lll-agent --providers PATH [--state-dir PATH] [--conversation ID] [--workspace PATH|--no-workspace] [PROMPT]
       lll-agent bridge
       lll-agent daemon --config PATH|--providers PATH [--socket PATH] [--state-dir PATH] [--conversation ID]
       lll-agent daemon status|shutdown [--socket PATH]
       lll-agent task list|add|status|remove|remind [OPTIONS]
       lll-agent conversation reroll [OPTIONS]
       lll-agent subagent dispatch [--socket PATH] [OPTIONS] [PROMPT]
       lll-agent subagent query [--socket PATH] [--uid UID]
       lll-agent subagent control [--socket PATH] --action ACTION [OPTIONS]
       lll-agent --print-default-config
       lll-agent --help

The daemon stays in the foreground. Clients never start a daemon automatically.
Both endpoint modes register calc, echo, dispatch_sub_agent, query_sub_agent,
control_sub_agent, and update_task_list. --mcp-config additionally registers
query_task and the configured MCP tools; without it query_task stays unregistered.
Every run also opens a workspace and registers read_file, write_file,
apply_patch, run_command and workspace_map. --workspace sets the root (default:
the working directory) and --no-workspace leaves those five tools out.
Missing prompts are read from piped stdin. Use -- before a positional prompt
beginning with a hyphen.

Interactive mode:
  With no prompt and a terminal on stdin, lll-agent opens a full-screen chat
  interface. --plain keeps the line-oriented mode, which is also chosen
  automatically when stdin or stdout is not a terminal. See docs/tui.md.

Bridge mode:
  bridge                  Serve the loop over stdin/stdout as LF-terminated JSON
                          for a host process that owns credentials, HTTP and
                          platform tools. Takes no options: the host sends
                          `open`, `run`, `abort` and `shutdown`, and answers the
                          bridge's `model_request`, `tool_request` and
                          `approval_request` frames. See docs/host-bridge.md.

Endpoint options:
  --config PATH           One OpenAI-compatible endpoint in JSON.
  --providers PATH        Provider routes and credentials in JSON or YAML.
  --buffered-request      Content-Length upload (only with --config).
  --mcp-config PATH       Optional MCP servers document in JSON. Applies to
                          --config and --providers, one-shot and daemon.
  --state-dir PATH        Task-list state root (default: $LLL_AGENT_STATE_DIR,
                          $XDG_STATE_HOME/lll-agent, or ~/.local/state/lll-agent).
  --conversation ID       Resume a task-list conversation. One-shot runs use a
                          fresh id by default; the daemon root defaults to cli/main.

Workspace options:
  --workspace PATH        Root the file and command tools are confined to.
  --no-workspace          Register no workspace tool at all.
  --allow-network NAME    Let NAME reach the network in an offline workspace.
                          Repeatable; applies to run_command only.
  --deny-command TEXT     Refuse any command line containing TEXT. Repeatable.
                          The workspace is masked and offline whenever strict
                          security is on, and a path that leaves it is refused.

Task options (daemon IPC is used when a daemon is reachable):
  task list [--conversation ID] [--json] [--local] [--socket PATH]
  task add --content TEXT [--id ID] [--status STATE] [--conversation ID]
  task status ID waiting|in_progress|completed|cancelled [--conversation ID]
  task remove ID [--conversation ID]
  task remind N|off [--conversation ID]
  conversation reroll [--conversation ID] [--json] [--local] [--socket PATH]
  Task state defaults to the most recent task list when --conversation is absent.

Dispatch options:
  --task TEXT             Task instead of a positional prompt or piped stdin.
  --name NAME             Optional display name.
  --background true|false Background dispatch (default true).
  --foreground            Wait for completion instead of background dispatch.
  --model ROUTE           Select a registered route (only --providers daemons).
  --approver parent|user|ancestor UID
                          Approver policy; ancestors are verified by the library.
  --allowed-tools LIST    Comma-separated tool names; empty means no tools.

Control options:
  --uid UID               Target child; required for reroll.
  --action ACTION         cancel|send_message|approval|reroll.
  --message TEXT          Required for send_message.
  --delivery MODE         inbox|interrupt (default inbox; send_message only).
  --approval-id ID        Required for approval.
  --decision approve|deny Required for approval; always a trusted user decision.
  --reason TEXT           Optional control reason.

All clients act for the daemon root parent main; no --parent or actor override.
Reroll cannot target a Completed child. Status and query print JSON.
Socket defaults to $XDG_RUNTIME_DIR/lll-agent/agent.sock, or
$TMPDIR/lll-agent-<effective-uid>/agent.sock. The parent must be private (0700).
See docs/subagents-cli.md for protocol limits and lifecycle/security details.
";

pub(super) enum Command {
    Help,
    PrintDefaultConfig,
    /// Serve the loop over stdin/stdout for a host process that owns the
    /// transport, credentials and platform tools.
    Bridge,
    Run(RunArgs),
    Daemon(DaemonArgs),
    Client(ClientArgs),
    Task(TaskArgs),
    Conversation(ConversationArgs),
}

/// Where a run gets its endpoint and its limits.
///
/// Cloned into the interactive worker so `/new` and `/workspace` can rebuild
/// through the same assembly path that started the session.
#[derive(Clone)]
pub(super) struct AgentSource {
    pub(super) config: Option<PathBuf>,
    pub(super) providers: Option<PathBuf>,
    /// Independent of the endpoint source: it selects MCP servers, not a model.
    pub(super) mcp_config: Option<PathBuf>,
    pub(super) buffered_request: bool,
    /// Root task-list persistence root. Defaults to the platform state directory.
    pub(super) state_dir: Option<PathBuf>,
    /// Opaque task-list conversation slot for this root run. The caller fills a
    /// default (a fresh one-shot slot, or `cli/main` for the daemon).
    pub(super) conversation: Option<String>,
    /// Workspace root. `None` means the process working directory; `Some(None)`
    /// means the operator disabled the workspace tools with `--no-workspace`.
    pub(super) workspace: Option<Option<PathBuf>>,
    /// Programs allowed to reach the network in an otherwise offline workspace.
    pub(super) allow_network: Vec<String>,
    /// Programs refused by the tool safety module.
    pub(super) deny_commands: Vec<String>,
}

pub(super) struct RunArgs {
    pub(super) source: AgentSource,
    pub(super) prompt: Option<String>,
    /// Use the line-oriented mode instead of the interactive interface.
    ///
    /// Automatic when stdout is not a terminal, so piping still works without a
    /// flag; explicit for a terminal that cannot do raw mode.
    pub(super) plain: bool,
}

pub(super) struct DaemonArgs {
    pub(super) source: AgentSource,
    pub(super) socket: Option<PathBuf>,
}

pub(super) struct ClientArgs {
    pub(super) socket: Option<PathBuf>,
    pub(super) operation: ClientOperation,
}

pub(super) enum ClientOperation {
    Dispatch {
        request: DispatchRequest,
        task: Option<String>,
    },
    Query {
        uid: Option<String>,
    },
    Control(ControlRequest),
    Status,
    Shutdown,
}

pub(super) struct TaskArgs {
    pub(super) socket: Option<PathBuf>,
    pub(super) state_dir: Option<PathBuf>,
    pub(super) conversation: Option<String>,
    pub(super) json: bool,
    pub(super) local: bool,
    pub(super) action: TaskCliAction,
}

pub(super) enum TaskCliAction {
    List,
    Add {
        id: Option<String>,
        content: String,
        status: TaskStatus,
    },
    SetStatus {
        id: String,
        status: TaskStatus,
    },
    Remove {
        id: String,
    },
    SetReminder {
        every: u32,
    },
}

pub(super) struct ConversationArgs {
    pub(super) socket: Option<PathBuf>,
    pub(super) state_dir: Option<PathBuf>,
    pub(super) conversation: Option<String>,
    pub(super) json: bool,
    pub(super) local: bool,
}

pub(super) type Arguments = std::iter::Peekable<std::vec::IntoIter<OsString>>;

pub(super) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, &'static str> {
    let mut args = args.into_iter().collect::<Vec<_>>().into_iter().peekable();
    match args.peek().and_then(|arg| arg.to_str()) {
        Some("--help" | "-h") => {
            args.next();
            return if args.next().is_none() {
                Ok(Command::Help)
            } else {
                Err("--help is a standalone option")
            };
        }
        Some("--print-default-config") => {
            args.next();
            return if args.next().is_none() {
                Ok(Command::PrintDefaultConfig)
            } else {
                Err("--print-default-config is a standalone option")
            };
        }
        Some("bridge") => {
            args.next();
            return if args.next().is_none() {
                Ok(Command::Bridge)
            } else {
                Err("bridge takes no options; it speaks the protocol on stdin/stdout")
            };
        }
        Some("subagent") => {
            args.next();
            return subagent::parse(args);
        }
        Some("task") => {
            args.next();
            return task::parse_task(args);
        }
        Some("conversation") => {
            args.next();
            return task::parse_conversation(args);
        }
        Some("daemon") => {
            args.next();
            if matches!(
                args.peek().and_then(|arg| arg.to_str()),
                Some("status" | "shutdown")
            ) {
                return subagent::parse_daemon_client(args);
            }
            return parse_source(args, true);
        }
        _ => {}
    }
    parse_source(args, false)
}

fn parse_source(mut args: Arguments, daemon: bool) -> Result<Command, &'static str> {
    let mut config = None;
    let mut providers = None;
    let mut mcp_config = None;
    let mut buffered_request = false;
    let mut state_dir = None;
    let mut conversation = None;
    let mut workspace = None;
    let mut allow_network: Vec<String> = Vec::new();
    let mut deny_commands: Vec<String> = Vec::new();
    let mut socket = None;
    let mut prompt = None;
    let mut plain = false;
    let mut positional_only = false;
    let mut seen = BTreeSet::new();
    while let Some(arg) = args.next() {
        if !positional_only {
            match arg.to_str() {
                Some("--") if !daemon => {
                    positional_only = true;
                    continue;
                }
                Some("--help" | "-h") => return Ok(Command::Help),
                Some("--config") => {
                    unique(&mut seen, "config")?;
                    config = Some(path_value(&mut args)?);
                    continue;
                }
                Some("--providers") => {
                    unique(&mut seen, "providers")?;
                    providers = Some(path_value(&mut args)?);
                    continue;
                }
                Some("--mcp-config") => {
                    unique(&mut seen, "mcp-config")?;
                    mcp_config = Some(path_value(&mut args)?);
                    continue;
                }
                Some("--buffered-request") => {
                    unique(&mut seen, "buffered-request")?;
                    buffered_request = true;
                    continue;
                }
                Some("--state-dir") => {
                    unique(&mut seen, "state-dir")?;
                    state_dir = Some(path_value(&mut args)?);
                    continue;
                }
                Some("--conversation") => {
                    unique(&mut seen, "conversation")?;
                    conversation = Some(conversation_value(&mut args)?);
                    continue;
                }
                Some("--workspace") => {
                    unique(&mut seen, "workspace")?;
                    workspace = Some(Some(path_value(&mut args)?));
                    continue;
                }
                Some("--no-workspace") => {
                    unique(&mut seen, "no-workspace")?;
                    workspace = Some(None);
                    continue;
                }
                Some("--allow-network") => {
                    allow_network.push(text_value(&mut args)?);
                    continue;
                }
                Some("--deny-command") => {
                    deny_commands.push(text_value(&mut args)?);
                    continue;
                }
                Some("--plain") if !daemon => {
                    unique(&mut seen, "plain")?;
                    plain = true;
                    continue;
                }
                Some("--socket") if daemon => {
                    unique(&mut seen, "socket")?;
                    socket = Some(path_value(&mut args)?);
                    continue;
                }
                Some(value) if value.starts_with('-') => return Err("unrecognized option"),
                _ => {}
            }
        }
        if daemon {
            return Err("daemon does not accept a prompt or positional arguments");
        }
        if prompt.is_some() {
            return Err("provide one prompt argument or pipe a prompt to stdin");
        }
        prompt = Some(arg.into_string().map_err(|_| "prompt must be UTF-8")?);
    }
    match (&config, &providers) {
        (Some(_), Some(_)) => return Err("--config and --providers are mutually exclusive"),
        (None, None) => return Err("--config or --providers is required"),
        _ => {}
    }
    if buffered_request && providers.is_some() {
        return Err("--buffered-request only applies to --config");
    }
    let source = AgentSource {
        config,
        providers,
        mcp_config,
        buffered_request,
        state_dir,
        conversation,
        workspace,
        allow_network,
        deny_commands,
    };
    if daemon {
        Ok(Command::Daemon(DaemonArgs { source, socket }))
    } else {
        Ok(Command::Run(RunArgs {
            source,
            prompt,
            plain,
        }))
    }
}

fn unique(seen: &mut BTreeSet<&'static str>, key: &'static str) -> Result<(), &'static str> {
    if seen.insert(key) {
        Ok(())
    } else {
        Err("option may only be supplied once")
    }
}

fn value(args: &mut Arguments) -> Result<OsString, &'static str> {
    let value = args.next().ok_or("option requires a value")?;
    if value.is_empty() || value.to_string_lossy().starts_with("--") {
        return Err(
            "option requires a value; use a positional prompt after -- for leading hyphens",
        );
    }
    Ok(value)
}

fn text_value(args: &mut Arguments) -> Result<String, &'static str> {
    value(args)?
        .into_string()
        .map_err(|_| "option value must be UTF-8")
}

fn conversation_value(args: &mut Arguments) -> Result<String, &'static str> {
    let value = text_value(args)?;
    if value.trim().is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        return Err("conversation must be nonempty and at most 256 bytes");
    }
    Ok(value)
}

fn path_value(args: &mut Arguments) -> Result<PathBuf, &'static str> {
    value(args).map(PathBuf::from)
}

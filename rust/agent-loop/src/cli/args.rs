mod subagent;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::PathBuf;

use lll_agent_loop::subagent::{ControlRequest, DispatchRequest};

pub(super) const HELP: &str = "\
Usage: lll-agent --config PATH [--buffered-request] [PROMPT]
       lll-agent --providers PATH [PROMPT]
       lll-agent daemon --config PATH|--providers PATH [--socket PATH]
       lll-agent daemon status|shutdown [--socket PATH]
       lll-agent subagent dispatch [--socket PATH] [OPTIONS] [PROMPT]
       lll-agent subagent query [--socket PATH] [--uid UID]
       lll-agent subagent control [--socket PATH] --action ACTION [OPTIONS]
       lll-agent --print-default-config
       lll-agent --help

The daemon stays in the foreground. Clients never start a daemon automatically.
Both endpoint modes register calc, echo, dispatch_sub_agent, query_sub_agent,
and control_sub_agent. --mcp-config additionally registers query_task and the
configured MCP tools; without it query_task stays unregistered. Missing prompts
are read from piped stdin. Use -- before a positional prompt beginning with a
hyphen.

Endpoint options:
  --config PATH           One OpenAI-compatible endpoint in JSON.
  --providers PATH        Provider routes and credentials in JSON or YAML.
  --buffered-request      Content-Length upload (only with --config).
  --mcp-config PATH       Optional MCP servers document in JSON. Applies to
                          --config and --providers, one-shot and daemon.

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
    Run(RunArgs),
    Daemon(DaemonArgs),
    Client(ClientArgs),
}

pub(super) struct AgentSource {
    pub(super) config: Option<PathBuf>,
    pub(super) providers: Option<PathBuf>,
    /// Independent of the endpoint source: it selects MCP servers, not a model.
    pub(super) mcp_config: Option<PathBuf>,
    pub(super) buffered_request: bool,
}

pub(super) struct RunArgs {
    pub(super) source: AgentSource,
    pub(super) prompt: Option<String>,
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
        Some("subagent") => {
            args.next();
            return subagent::parse(args);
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
    let mut socket = None;
    let mut prompt = None;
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
    };
    if daemon {
        Ok(Command::Daemon(DaemonArgs { source, socket }))
    } else {
        Ok(Command::Run(RunArgs { source, prompt }))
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

fn path_value(args: &mut Arguments) -> Result<PathBuf, &'static str> {
    value(args).map(PathBuf::from)
}

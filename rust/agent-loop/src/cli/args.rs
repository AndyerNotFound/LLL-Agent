//! Clap command definitions; execution lives in the parent CLI module.

use std::path::PathBuf;
use clap::{Args, Parser, Subcommand, ValueEnum};
use super::default_config_path;
use crate::providers::store::ConfigFormat;

#[derive(Debug, Parser)]
#[command(
    name = "lll-agent",
    version,
    about = "Provider configuration and prompt runner for the LLL-Agent loop",
    long_about = "Provider configuration and prompt runner for the LLL-Agent loop.\n\n\
                  Configuration commands are offline: they never resolve a key, never open a \
                  socket and never print a credential. `run` sends a real request through the \
                  selected route; `providers test` does the same once, only with --confirm-cost."
)]
pub struct Cli {
    /// Provider configuration file (JSON or YAML). Prefer passing this explicitly.
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        default_value_os_t = default_config_path()
    )]
    pub config: PathBuf,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create, inspect or validate the configuration file.
    Config {
        #[command(subcommand)]
        cmd: ConfigCommand,
    },
    /// Manage provider entries.
    Providers {
        #[command(subcommand)]
        cmd: ProvidersCommand,
    },
    /// Manage provider API keys.
    Keys {
        #[command(subcommand)]
        cmd: KeysCommand,
    },
    /// Manage routes.
    Routes {
        #[command(subcommand)]
        cmd: RoutesCommand,
    },
    /// Run one prompt through a route.
    Run(RunArgs),
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Write a new configuration file. Never overwrites an existing one.
    Init(InitArgs),
    /// Print the configuration with every secret redacted.
    Show(ShowArgs),
    /// Check the configuration offline (no key is resolved).
    Validate,
    /// Change top-level fields such as `default_route`.
    Set(ConfigSetArgs),
    /// Replace the whole configuration from stdin (JSON or YAML).
    Import(ImportArgs),
}

#[derive(Debug, Args)]
pub struct ConfigSetArgs {
    /// Route used when `run` is called without `--route`.
    #[arg(long = "default-route", value_name = "NAME")]
    pub default_route: Option<String>,
    /// Configuration schema version.
    #[arg(long, value_name = "N")]
    pub version: Option<u32>,
    #[command(flatten)]
    pub modify: ModifyArgs,
}

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Format to write. Defaults to the `--config` extension.
    #[arg(long, value_enum, value_name = "FORMAT")]
    pub format: Option<FormatArg>,
    /// Write an empty skeleton instead of the placeholder template.
    #[arg(long)]
    pub empty: bool,
}

#[derive(Debug, Args)]
pub struct ShowArgs {
    /// Print YAML instead of JSON.
    #[arg(long)]
    pub yaml: bool,
}

#[derive(Debug, Args)]
pub struct ImportArgs {
    #[command(flatten)]
    pub modify: ModifyArgs,
}

#[derive(Debug, Subcommand)]
pub enum ProvidersCommand {
    /// List providers with secrets redacted.
    List(ListArgs),
    /// Add a new provider (optionally with its first key).
    Add(ProviderAddArgs),
    /// Update a provider, either field by field or from a full definition on stdin.
    Set(ProviderSetArgs),
    /// Remove a provider.
    Remove(ProviderRemoveArgs),
    /// Send one minimal request to a provider (costs tokens, needs --confirm-cost).
    Test(ProviderTestArgs),
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Print YAML instead of JSON.
    #[arg(long)]
    pub yaml: bool,
}

#[derive(Debug, Args)]
pub struct ProviderAddArgs {
    /// Provider id referenced by routes.
    #[arg(long, value_name = "ID")]
    pub id: String,
    /// Wire protocol: openai_chat, openai_responses, anthropic or gemini.
    #[arg(long, value_name = "PROTOCOL")]
    pub protocol: String,
    /// Upstream base URL, for example https://api.example.invalid/v1.
    #[arg(long, value_name = "URL")]
    pub base_url: Option<String>,
    /// Optional protocol version string sent by the adapter.
    #[arg(long, value_name = "VERSION")]
    pub api_version: Option<String>,
    /// Read extra headers from a JSON/YAML object file (repeatable).
    #[arg(long = "header-file", value_name = "PATH")]
    pub header_file: Vec<PathBuf>,
    /// Read extra headers from stdin as a JSON/YAML object.
    #[arg(long = "header-stdin")]
    pub header_stdin: bool,
    /// Read the proxy route from a JSON/YAML file.
    #[arg(long = "proxy-file", value_name = "PATH")]
    pub proxy_file: Option<PathBuf>,
    /// Read the proxy route from stdin.
    #[arg(long = "proxy-stdin")]
    pub proxy_stdin: bool,
    /// Id of the first key to create with this provider.
    #[arg(long = "key-id", value_name = "ID")]
    pub key_id: Option<String>,
    /// Environment variable holding the first key.
    #[arg(long = "key-env", value_name = "NAME")]
    pub key_env: Option<String>,
    /// File holding the first key.
    #[arg(long = "key-file", value_name = "PATH")]
    pub key_file: Option<PathBuf>,
    /// Read the first key from stdin and store it inline.
    #[arg(long = "key-stdin")]
    pub key_stdin: bool,
    /// The first key needs no credential.
    #[arg(long = "key-none")]
    pub key_none: bool,
    #[command(flatten)]
    pub modify: ModifyArgs,
}

impl ProviderAddArgs {
    pub(super) fn first_key(&self) -> SecretFlags {
        SecretFlags {
            env: self.key_env.clone(),
            file: self.key_file.clone(),
            stdin: self.key_stdin,
            none: self.key_none,
        }
    }
}

#[derive(Debug, Args)]
pub struct ProviderSetArgs {
    /// Provider id to update.
    #[arg(long, value_name = "ID")]
    pub id: String,
    /// Replace the whole provider with a definition read from stdin.
    #[arg(long = "from-stdin")]
    pub from_stdin: bool,
    /// Wire protocol: openai_chat, openai_responses, anthropic or gemini.
    #[arg(long, value_name = "PROTOCOL")]
    pub protocol: Option<String>,
    /// Upstream base URL.
    #[arg(long = "base-url", value_name = "URL")]
    pub base_url: Option<String>,
    /// Drop base_url so the adapter uses its protocol default.
    #[arg(long = "clear-base-url")]
    pub clear_base_url: bool,
    /// Protocol version string.
    #[arg(long = "api-version", value_name = "VERSION")]
    pub api_version: Option<String>,
    /// Merge extra headers from a JSON/YAML object file (repeatable).
    #[arg(long = "header-file", value_name = "PATH")]
    pub header_file: Vec<PathBuf>,
    /// Merge extra headers from stdin as a JSON/YAML object.
    #[arg(long = "header-stdin")]
    pub header_stdin: bool,
    /// Replace the proxy route from a JSON/YAML file.
    #[arg(long = "proxy-file", value_name = "PATH")]
    pub proxy_file: Option<PathBuf>,
    /// Replace the proxy route from stdin.
    #[arg(long = "proxy-stdin")]
    pub proxy_stdin: bool,
    /// Remove the provider proxy route.
    #[arg(long = "clear-proxy")]
    pub clear_proxy: bool,
    #[command(flatten)]
    pub modify: ModifyArgs,
}

#[derive(Debug, Args)]
pub struct ProviderRemoveArgs {
    /// Provider id to remove.
    #[arg(long, value_name = "ID")]
    pub id: String,
    #[command(flatten)]
    pub modify: ModifyArgs,
}

#[derive(Debug, Args)]
pub struct ProviderTestArgs {
    /// Provider id to probe.
    #[arg(long, value_name = "ID")]
    pub id: String,
    /// Upstream model id to send. Defaults to a model already routed to this provider.
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,
    /// Send one real request upstream. This may cost tokens.
    #[arg(long = "confirm-cost")]
    pub confirm_cost: bool,
}

#[derive(Debug, Subcommand)]
pub enum KeysCommand {
    /// Add a key to a provider.
    Add(KeysAddArgs),
    /// Remove a key from a provider.
    Remove(KeysRemoveArgs),
    /// Mark a key as usable.
    Enable(KeysToggleArgs),
    /// Mark a key as unusable without deleting it.
    Disable(KeysToggleArgs),
}

#[derive(Debug, Args)]
pub struct KeysAddArgs {
    /// Provider that owns the key.
    #[arg(long, value_name = "ID")]
    pub provider: String,
    /// Key id, referenced by route candidate selectors.
    #[arg(long = "key-id", value_name = "ID")]
    pub key_id: String,
    /// Relative selection weight inside the route.
    #[arg(long, default_value_t = 1)]
    pub weight: u32,
    /// Per-key concurrency ceiling.
    #[arg(long = "max-in-flight", default_value_t = 4)]
    pub max_in_flight: usize,
    /// Create the key disabled.
    #[arg(long)]
    pub disabled: bool,
    /// Optional rate-limit group shared with other keys.
    #[arg(long = "rate-limit-group", value_name = "GROUP")]
    pub rate_limit_group: Option<String>,
    /// Read the key proxy route from a JSON/YAML file.
    #[arg(long = "proxy-file", value_name = "PATH")]
    pub proxy_file: Option<PathBuf>,
    #[command(flatten)]
    pub secret: SecretFlags,
    #[command(flatten)]
    pub modify: ModifyArgs,
}

#[derive(Debug, Args)]
pub struct KeysRemoveArgs {
    /// Provider that owns the key.
    #[arg(long, value_name = "ID")]
    pub provider: String,
    /// Key id to remove.
    #[arg(long = "key-id", value_name = "ID")]
    pub key_id: String,
    #[command(flatten)]
    pub modify: ModifyArgs,
}

#[derive(Debug, Args)]
pub struct KeysToggleArgs {
    /// Provider that owns the key.
    #[arg(long, value_name = "ID")]
    pub provider: String,
    /// Key id to change.
    #[arg(long = "key-id", value_name = "ID")]
    pub key_id: String,
    #[command(flatten)]
    pub modify: ModifyArgs,
}

/// Secret source flags. Exactly one of them must be present.
#[derive(Debug, Clone, Default, Args)]
pub struct SecretFlags {
    /// Environment variable read when a request is made. The name is stored, not a value.
    #[arg(long, value_name = "NAME")]
    pub env: Option<String>,
    /// File read when a request is made. The path is stored, not a value.
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,
    /// Read the secret from stdin and store it inline (file mode 0600).
    #[arg(long)]
    pub stdin: bool,
    /// No credential is required for this key.
    #[arg(long)]
    pub none: bool,
}

#[derive(Debug, Subcommand)]
pub enum RoutesCommand {
    /// Create or update a route.
    Set(RouteSetArgs),
    /// Remove a route.
    Remove(RouteRemoveArgs),
    /// Explain how a route resolves, offline.
    Explain(RouteExplainArgs),
}

#[derive(Debug, Args)]
pub struct RouteSetArgs {
    /// Route name, also the value of `AgentConfig.model`.
    #[arg(long, value_name = "NAME")]
    pub name: String,
    /// Replace the whole route with a definition read from stdin.
    #[arg(long = "from-stdin")]
    pub from_stdin: bool,
    /// Selection strategy: ordered, round_robin or weighted.
    #[arg(long, value_name = "STRATEGY")]
    pub strategy: Option<String>,
    /// Attempts allowed across the whole candidate list.
    #[arg(long = "max-attempts", value_name = "N")]
    pub max_attempts: Option<usize>,
    /// Wall-clock budget for the whole route.
    #[arg(long = "total-timeout-millis", value_name = "MS")]
    pub total_timeout_millis: Option<u64>,
    /// Cooldown applied to a candidate after a rate limit.
    #[arg(long = "cooldown-millis", value_name = "MS")]
    pub cooldown_millis: Option<u64>,
    /// Default completion budget for the route.
    #[arg(long = "max-tokens", value_name = "N")]
    pub max_tokens: Option<u32>,
    /// Candidate as provider:model[:priority[:weight[:keys=k1,k2]]] (repeatable).
    #[arg(long, value_name = "CANDIDATE")]
    pub candidate: Vec<String>,
    #[command(flatten)]
    pub modify: ModifyArgs,
}

#[derive(Debug, Args)]
pub struct RouteRemoveArgs {
    /// Route name to remove.
    #[arg(long, value_name = "NAME")]
    pub name: String,
    #[command(flatten)]
    pub modify: ModifyArgs,
}

#[derive(Debug, Args)]
pub struct RouteExplainArgs {
    /// Route to explain. Defaults to `default_route`.
    #[arg(long, value_name = "NAME")]
    pub route: Option<String>,
    /// Print YAML instead of JSON.
    #[arg(long)]
    pub yaml: bool,
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// Route to run. Defaults to the configured `default_route`.
    #[arg(long, value_name = "NAME")]
    pub route: Option<String>,
    /// Stream model text as it arrives (the default).
    #[arg(long, conflicts_with = "no_stream")]
    pub stream: bool,
    /// Wait for the complete reply before printing anything.
    #[arg(long = "no-stream")]
    pub no_stream: bool,
    /// Optional system prompt.
    #[arg(long, value_name = "TEXT")]
    pub system: Option<String>,
    /// Step ceiling for this run.
    #[arg(long = "max-steps", value_name = "N")]
    pub max_steps: Option<usize>,
    /// Read the prompt from stdin instead of argv.
    #[arg(long = "prompt-stdin")]
    pub prompt_stdin: bool,
    /// Prompt words (joined with single spaces).
    #[arg(value_name = "PROMPT")]
    pub prompt: Vec<String>,
}

/// Edits shared by every command that rewrites an existing file.
#[derive(Debug, Clone, Default, Args)]
pub struct ModifyArgs {
    /// Rewrite an existing YAML config. YAML reserialization drops comments.
    #[arg(long)]
    pub rewrite_yaml: bool,
    /// Persist the change even when `validate` would reject the result.
    #[arg(long)]
    pub allow_invalid: bool,
}

/// Output format selector for `config init`.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum FormatArg {
    Json,
    Yaml,
}

impl FormatArg {
    pub(super) fn config_format(self) -> ConfigFormat {
        match self {
            Self::Json => ConfigFormat::Json,
            Self::Yaml => ConfigFormat::Yaml,
        }
    }
}


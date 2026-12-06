use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "lll-agent",
    version,
    about = "LLL-Agent native preview (offline)",
    long_about = "LLL-Agent native preview. Includes offline environment diagnostics and real inbox/tool-approval demonstrations. Configuration and resource data use ~/.lllwa in the current user's home directory, regardless of the working directory or XDG settings. Diagnostic/demo scratch data use ~/.lllwa/tmp and are removed after the command. No model calls, provider configuration, or API keys are used in this preview."
)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Check ~/.lllwa storage and SQLite/inbox; existing user files are preserved.
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Exercise the real approval pipeline using a harmless, in-memory echo tool.
    Demo {
        #[arg(long, value_enum, default_value_t = Decision::Approve)]
        decision: Decision,
        #[arg(long, value_enum, default_value_t = Route::Parent)]
        route: Route,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Decision {
    Approve,
    Deny,
    Unavailable,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Route {
    Root,
    Parent,
    Fallback,
}

//! `lll-agent` binary entry point.

fn main() -> std::process::ExitCode {
    lll_agent_loop::cli::main_entry()
}

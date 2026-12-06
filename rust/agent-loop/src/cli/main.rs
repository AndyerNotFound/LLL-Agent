mod args;
mod daemon;
mod factory;
mod protocol;
mod settings;
mod task;

use args::{Command, RunArgs};
use lll_agent_loop::agent::GenericAgent;
use lll_agent_loop::RunStatus;
use settings::Settings;
use std::env;
use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let command = match args::parse(env::args_os().skip(1)) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("lll-agent: {error}. See --help for usage.");
            return ExitCode::from(2);
        }
    };
    let mut output = io::stdout().lock();
    let result = match command {
        Command::Help => output
            .write_all(args::HELP.as_bytes())
            .map_err(output_error),
        Command::PrintDefaultConfig => print_default_config(&mut output),
        Command::Run(args) => run(args, &mut output),
        Command::Daemon(args) => daemon::run(args),
        Command::Client(args) => daemon::client(args, &mut output),
        Command::Task(args) => task::run(args, &mut output),
        Command::Conversation(args) => task::run_conversation(args, &mut output),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("lll-agent: {error}");
            ExitCode::FAILURE
        }
    }
}

fn print_default_config(output: &mut impl Write) -> Result<(), String> {
    serde_json::to_writer_pretty(&mut *output, &Settings::default())
        .map_err(|_| "could not write the configuration template")?;
    output.write_all(b"\n").map_err(output_error)
}

fn run(mut args: RunArgs, output: &mut impl Write) -> Result<(), String> {
    if args.source.conversation.is_none() {
        args.source.conversation = Some(format!("run-{:016x}", fastrand::u64(..)));
    }
    let mut ready = factory::build(&args.source)?;
    let prompt = read_prompt(args.prompt, ready.max_prompt_bytes)?;
    let result = run_agent(&mut ready.agent, &prompt, output);
    ready.agent.runtime().cancel_all_subagents();
    result
}

fn run_agent(
    agent: &mut GenericAgent,
    prompt: &str,
    output: &mut impl Write,
) -> Result<(), String> {
    let mut wrote_text = false;
    let mut ended_with_newline = false;
    let result = agent.run_with_deltas(prompt, &mut |delta| {
        output.write_all(delta.as_bytes())?;
        output.flush()?;
        wrote_text = true;
        ended_with_newline = delta.ends_with('\n');
        Ok(())
    });
    if wrote_text && !ended_with_newline {
        output.write_all(b"\n").map_err(output_error)?;
        output.flush().map_err(output_error)?;
    }
    match result.status {
        RunStatus::Completed => Ok(()),
        RunStatus::MaxSteps => Err("agent reached its step limit".into()),
        RunStatus::Aborted | RunStatus::Error => {
            Err("agent did not finish; model diagnostics are withheld".into())
        }
    }
}

fn read_prompt(prompt: Option<String>, max_bytes: usize) -> Result<String, String> {
    let prompt = if let Some(prompt) = prompt {
        prompt
    } else {
        let stdin = io::stdin();
        if stdin.is_terminal() {
            return Err("provide a prompt argument or pipe a prompt to stdin".into());
        }
        let mut prompt = String::new();
        stdin
            .lock()
            .take(max_bytes as u64 + 1)
            .read_to_string(&mut prompt)
            .map_err(|_| "could not read a UTF-8 prompt from stdin")?;
        prompt
    };
    if prompt.len() > max_bytes {
        return Err("prompt exceeds the configured request size limit".into());
    }
    if prompt.trim().is_empty() {
        return Err("prompt must be nonempty".into());
    }
    Ok(prompt)
}

fn output_error(_: io::Error) -> String {
    "could not write to stdout".into()
}

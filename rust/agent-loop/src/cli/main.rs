mod args;
mod chat;
mod daemon;
mod factory;
mod protocol;
mod settings;
mod task;
mod tui;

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
        Command::Bridge => {
            // The bridge owns stdout for its protocol; anything the loop would
            // otherwise print must not interleave with a frame.
            drop(output);
            let end = lll_agent_loop::host_bridge::serve_stdio();
            return match end {
                lll_agent_loop::host_bridge::SessionEnd::Shutdown
                | lll_agent_loop::host_bridge::SessionEnd::Closed => ExitCode::SUCCESS,
                lll_agent_loop::host_bridge::SessionEnd::Rejected(detail) => {
                    eprintln!("lll-agent: bridge rejected the session: {detail}");
                    ExitCode::FAILURE
                }
            };
        }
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
    // A prompt argument or piped stdin means one turn: there is nothing to
    // interact with, and entering raw mode would fight the pipe. Only an
    // interactive terminal with no prompt starts the interface.
    let interactive = !args.plain && args.prompt.is_none() && io::stdin().is_terminal();
    if interactive {
        return run_interactive(&args.source);
    }
    let mut ready = factory::build(&args.source)?;
    let prompt = read_prompt(args.prompt, ready.max_prompt_bytes)?;
    let result = run_agent(&mut ready.agent, &prompt, output);
    ready.agent.runtime().cancel_all_subagents();
    result
}

/// Serve turns through the interactive interface until the user leaves.
fn run_interactive(source: &args::AgentSource) -> Result<(), String> {
    let mut chat = chat::Chat::start(source)?;
    // Taken before the host borrows `chat` mutably: the interface owns the
    // update channel for the session, and `poll_tools` needs `&mut chat`.
    let updates = chat.take_updates();
    let stdin = io::stdin();
    // The interface owns the screen; a failure here means the terminal refused
    // raw mode, which is worth reporting plainly rather than drawing garbage.
    let result = tui::run(
        ChatHost { chat: &mut chat },
        updates,
        io::BufReader::new(stdin),
    );
    chat.shutdown();
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::Unsupported => Err(format!(
            "{error}; run with --plain for the line-oriented mode"
        )),
        Err(error) => Err(format!("the interface stopped: {error}")),
    }
}

/// The interface's host, forwarding to the worker and the shared runtime.
///
/// It exists because the TUI must not know about `Chat`: the interface reports
/// intent, and this adapter decides whether that means a channel message, a
/// cancellation token, or draining the inbox.
struct ChatHost<'a> {
    chat: &'a mut chat::Chat,
}

impl tui::Host for ChatHost<'_> {
    fn submit(&mut self, message: String) {
        self.chat.host().submit(message);
    }

    fn abort(&mut self) {
        // The worker is inside the turn and cannot read a message, so the token
        // is the only prompt path. The message is still sent so an idle worker
        // stops too.
        self.chat.abort();
        self.chat.host().abort();
    }

    fn decide(&mut self, decision: tui::Decision) {
        self.chat.host().decide(decision);
    }

    fn poll(&mut self) -> Vec<tui::Update> {
        // Tool results arrive on the runtime's inbox, not on the update channel:
        // the loop reports text and nothing else, so without this the interface
        // would show a model answering from tools the user never saw run.
        self.chat.poll_tools()
    }

    fn command(&mut self, invocation: tui::Invocation) {
        // A command is queued like a message: the worker owns the agent, so the
        // answer arrives as a report rather than as a return value.
        self.chat.host().command(invocation);
    }

    fn world(&mut self) -> tui::World {
        // Read from the shared runtime, so the first frame already knows the
        // model and the tool list; the workspace base arrives from the worker.
        self.chat.world()
    }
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

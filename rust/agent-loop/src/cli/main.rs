mod args;
mod settings;

use args::{Command, RunArgs};
use lll_agent_loop::agent::GenericAgent;
use lll_agent_loop::openai::OpenAiCompatibleClient;
use lll_agent_loop::providers::store;
use lll_agent_loop::tools::{CalculatorTool, EchoTool};
use lll_agent_loop::{AgentConfig, RunStatus, ToolRegistry};
use settings::Settings;
use std::env;
use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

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

fn run(args: RunArgs, output: &mut impl Write) -> Result<(), String> {
    if let Some(path) = args.providers.as_deref() {
        if args.buffered_request {
            return Err("--buffered-request only applies to --config".into());
        }
        let (providers, _document) = store::load_config(path).map_err(|error| error.to_string())?;
        let prompt = read_prompt(args.prompt, providers.network.limits.max_request_bytes)?;
        let mut agent = GenericAgent::builder(AgentConfig::default())
            .providers(providers)
            .base_dir(path.parent().unwrap_or_else(|| std::path::Path::new(".")))
            .session("cli")
            .agent("main")
            .build()?;
        return run_agent(&mut agent, &prompt, output);
    }
    let path = args
        .config
        .as_deref()
        .ok_or("--config or --providers is required")?;
    let settings = Settings::load(path)?;
    let prompt = read_prompt(args.prompt, settings.network.limits.max_request_bytes)?;
    let model = OpenAiCompatibleClient::new(
        &settings.base_url,
        settings.api_key()?,
        Some(settings.model.clone()),
        Duration::from_millis(settings.network.limits.request_timeout_millis),
    )?
    .with_streaming_request(settings.stream_request && !args.buffered_request)
    .with_streaming_response(settings.stream_response);
    let config = AgentConfig {
        network: settings.network,
        model: settings.model,
        self_optimization: settings.self_optimization,
        ..AgentConfig::default()
    };
    let tools = ToolRegistry::new();
    tools.register(CalculatorTool);
    tools.register(EchoTool);
    let mut agent = GenericAgent::builder(config)
        .model(Arc::new(model))
        .tools(tools)
        .session("cli")
        .agent("main")
        .build()?;
    run_agent(&mut agent, &prompt, output)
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
        RunStatus::Aborted | RunStatus::Error => Err(result
            .error
            .unwrap_or_else(|| "agent did not finish".into())),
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

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

pub(super) const HELP: &str = "\
Usage: lll-agent --config PATH [--buffered-request] [PROMPT]
       lll-agent --print-default-config
       lll-agent --help

Run the Rust agent against an OpenAI-compatible Chat Completions endpoint.
Reads the prompt from piped stdin when PROMPT is omitted.
Use -- before a prompt that starts with a hyphen.

Options:
  --config PATH           Read model and network settings from JSON.
  --buffered-request      Send JSON with Content-Length for legacy endpoints.
  --print-default-config  Write a JSON configuration template to stdout.
  -h, --help              Show this help.
";

pub(super) enum Command {
    Help,
    PrintDefaultConfig,
    Run(RunArgs),
}

pub(super) struct RunArgs {
    pub(super) config: PathBuf,
    pub(super) buffered_request: bool,
    pub(super) prompt: Option<String>,
}

pub(super) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, &'static str> {
    let mut args = args.into_iter().peekable();
    match args.peek().and_then(|arg| arg.to_str()) {
        Some("--help" | "-h") => return Ok(Command::Help),
        Some("--print-default-config") => {
            args.next();
            return if args.next().is_none() {
                Ok(Command::PrintDefaultConfig)
            } else {
                Err("--print-default-config is a standalone option")
            };
        }
        _ => {}
    }
    let mut config = None;
    let mut buffered_request = false;
    let mut prompt = None;
    let mut positional_only = false;
    while let Some(arg) = args.next() {
        if !positional_only {
            match arg.to_str() {
                Some("--") => {
                    positional_only = true;
                    continue;
                }
                Some("--help" | "-h") => return Ok(Command::Help),
                Some("--config") => {
                    if config.is_some() {
                        return Err("--config may only be supplied once");
                    }
                    let path = args.next().ok_or("--config requires a path")?;
                    if path == OsStr::new("") || path == OsStr::new("--") {
                        return Err("--config requires a path");
                    }
                    config = Some(PathBuf::from(path));
                    continue;
                }
                Some("--buffered-request") => {
                    buffered_request = true;
                    continue;
                }
                Some(value) if value.starts_with('-') => return Err("unrecognized option"),
                _ => {}
            }
        }
        if prompt.is_some() {
            return Err("provide one prompt argument or pipe a prompt to stdin");
        }
        prompt = Some(arg.into_string().map_err(|_| "prompt must be UTF-8")?);
    }
    Ok(Command::Run(RunArgs {
        config: config.ok_or("--config is required")?,
        buffered_request,
        prompt,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Result<Command, &'static str> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn positional_prompt_can_start_with_a_hyphen() {
        let Command::Run(args) = parse_args(&[
            "--buffered-request",
            "--config",
            "config.json",
            "--",
            "--help",
        ])
        .unwrap() else {
            panic!("expected a run command");
        };
        assert_eq!(args.config, PathBuf::from("config.json"));
        assert!(args.buffered_request);
        assert_eq!(args.prompt.as_deref(), Some("--help"));
    }

    #[test]
    fn rejects_ambiguous_arguments_without_echoing_them() {
        assert_eq!(
            parse_args(&["--config", "settings.json", "prompt", "private"]).err(),
            Some("provide one prompt argument or pipe a prompt to stdin")
        );
        assert!(parse_args(&["--print-default-config", "prompt"]).is_err());
        assert!(parse_args(&["--config"]).is_err());
    }
}

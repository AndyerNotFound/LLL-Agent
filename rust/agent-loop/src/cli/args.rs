use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

pub(super) const HELP: &str = "\
Usage: lll-agent --config PATH [--buffered-request] [PROMPT]
       lll-agent --providers PATH [PROMPT]
       lll-agent --print-default-config
       lll-agent --help

Run the Rust agent through the generic pipeline: provider routing, the
host-owned network module, the harness, tools, and the inbox.
Reads the prompt from piped stdin when PROMPT is omitted.
Use -- before a prompt that starts with a hyphen.

Options:
  --config PATH           Read one OpenAI-compatible endpoint from JSON.
  --providers PATH        Read provider routes and credentials from JSON or YAML.
  --buffered-request      Send JSON with Content-Length for legacy endpoints
                          (only with --config).
  --print-default-config  Write a JSON configuration template to stdout.
  -h, --help              Show this help.
";

pub(super) enum Command {
    Help,
    PrintDefaultConfig,
    Run(RunArgs),
}

pub(super) struct RunArgs {
    pub(super) config: Option<PathBuf>,
    pub(super) providers: Option<PathBuf>,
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
    let mut providers = None;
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
                Some("--providers") => {
                    if providers.is_some() {
                        return Err("--providers may only be supplied once");
                    }
                    let path = args.next().ok_or("--providers requires a path")?;
                    if path == OsStr::new("") || path == OsStr::new("--") {
                        return Err("--providers requires a path");
                    }
                    providers = Some(PathBuf::from(path));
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
    match (config, providers) {
        (Some(config), None) => Ok(Command::Run(RunArgs {
            config: Some(config),
            providers: None,
            buffered_request,
            prompt,
        })),
        (None, Some(providers)) => Ok(Command::Run(RunArgs {
            config: None,
            providers: Some(providers),
            buffered_request,
            prompt,
        })),
        (Some(_), Some(_)) => Err("--config and --providers are mutually exclusive"),
        (None, None) => Err("--config or --providers is required"),
    }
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
        assert_eq!(args.config, Some(PathBuf::from("config.json")));
        assert!(args.providers.is_none());
        assert!(args.buffered_request);
        assert_eq!(args.prompt.as_deref(), Some("--help"));
    }

    #[test]
    fn providers_select_the_generic_agent_and_cannot_mix_with_config() {
        let Command::Run(args) =
            parse_args(&["--providers", "providers.yaml", "hello"]).unwrap()
        else {
            panic!("expected a run command");
        };
        assert!(args.config.is_none());
        assert_eq!(args.providers, Some(PathBuf::from("providers.yaml")));
        assert_eq!(args.prompt.as_deref(), Some("hello"));

        assert_eq!(
            parse_args(&["--config", "a.json", "--providers", "b.json"]).err(),
            Some("--config and --providers are mutually exclusive")
        );
        assert_eq!(
            parse_args(&["hello"]).err(),
            Some("--config or --providers is required")
        );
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

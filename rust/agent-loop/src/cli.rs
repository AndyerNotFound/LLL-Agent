//! `lll-agent` command line interface.
//!
//! Two halves, deliberately separated:
//!
//! * Offline configuration commands (`config`, `providers`, `keys`, `routes`) read and
//!   rewrite the provider configuration through [`store`](crate::providers::store).
//!   They never resolve an environment variable, never open a socket and never print a
//!   credential.
//! * `run` (and the explicit `providers test`) build a [`ProviderRouter`] and drive the
//!   agent loop through the shared network module.
//!
//! Raw secrets never arrive through `argv`: key material is only accepted as `--env
//! NAME`, `--file PATH`, `--stdin` or `--none`. Existing YAML is only rewritten when the
//! caller passes `--rewrite-yaml`, because reserializing YAML drops comments.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use clap::Parser;
use serde_json::{json, Value};

use crate::model::{ModelClient, ModelEvent};
use crate::network::ProxyRoute;
use crate::providers::store::{self, ConfigDocument, ConfigFormat, Expectation};
use crate::providers::{
    KeyConfig, ProviderConfig, ProviderError, ProviderRouter, ProvidersConfig, RouteConfig,
};
use crate::tools::{BackgroundTaskTool, CalculatorTool, EchoTool, QueryTaskTool, SubAgentTool};
use crate::{AgentConfig, AgentRuntime, RunStatus, ToolRegistry};

/// Route name used by `providers test` for its single-candidate probe.
const PROBE_ROUTE: &str = "__lll_probe__";

/// Prompt sent by `providers test`; deliberately tiny so a probe costs almost nothing.
const PROBE_PROMPT: &str = "Reply with the single word: ok";

/// Exit code used for usage errors, matching common CLI conventions.
const USAGE_EXIT_CODE: u8 = 2;

/// Parse the process arguments and run one command.
pub fn main_entry() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            return if error.use_stderr() {
                // Clap may quote an invalid value, including an accidentally
                // pasted credential. Print the category, never the raw argv.
                eprintln!(
                    "invalid command-line arguments ({:?}); run lll-agent --help",
                    error.kind()
                );
                ExitCode::from(USAGE_EXIT_CODE)
            } else {
                let _ = error.print();
                ExitCode::SUCCESS
            };
        }
    };
    match execute(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

pub mod args;
pub use args::*;

fn default_config_path() -> PathBuf {
    if let Some(explicit) = std::env::var_os("LLL_AGENT_CONFIG") {
        let path = PathBuf::from(explicit);
        if !path.as_os_str().is_empty() {
            return path;
        }
    }
    #[cfg(windows)]
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let base = PathBuf::from(appdata);
        if base.is_absolute() {
            return base.join("lll-agent").join("providers.json");
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        let base = PathBuf::from(xdg);
        if base.is_absolute() {
            return base.join("lll-agent").join("providers.json");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("lll-agent")
            .join("providers.json");
    }
    PathBuf::from(".lll-agent").join("providers.json")
}

fn execute(cli: Cli) -> Result<(), ProviderError> {
    let path = cli.config;
    match cli.command {
        Command::Config { cmd } => match cmd {
            ConfigCommand::Init(args) => config_init(&path, &args),
            ConfigCommand::Show(args) => config_show(&path, &args),
            ConfigCommand::Validate => config_validate(&path),
            ConfigCommand::Set(args) => config_set(&path, &args),
            ConfigCommand::Import(args) => config_import(&path, &args),
        },
        Command::Providers { cmd } => {
            let mut stdin = StdinUser::new();
            match cmd {
                ProvidersCommand::List(args) => providers_list(&path, &args),
                ProvidersCommand::Add(args) => providers_add(&path, &args, &mut stdin),
                ProvidersCommand::Set(args) => providers_set(&path, &args, &mut stdin),
                ProvidersCommand::Remove(args) => providers_remove(&path, &args),
                ProvidersCommand::Test(args) => providers_test(&path, &args),
            }
        }
        Command::Keys { cmd } => {
            let mut stdin = StdinUser::new();
            match cmd {
                KeysCommand::Add(args) => keys_add(&path, &args, &mut stdin),
                KeysCommand::Remove(args) => keys_remove(&path, &args),
                KeysCommand::Enable(args) => keys_toggle(&path, &args, true),
                KeysCommand::Disable(args) => keys_toggle(&path, &args, false),
            }
        }
        Command::Routes { cmd } => {
            let mut stdin = StdinUser::new();
            match cmd {
                RoutesCommand::Set(args) => routes_set(&path, &args, &mut stdin),
                RoutesCommand::Remove(args) => routes_remove(&path, &args),
                RoutesCommand::Explain(args) => routes_explain(&path, &args),
            }
        }
        Command::Run(args) => {
            let mut stdin = StdinUser::new();
            run_command(&path, &args, &mut stdin)
        }
    }
}

fn config_init(path: &Path, args: &InitArgs) -> Result<(), ProviderError> {
    if fs::symlink_metadata(path).is_ok() {
        return Err(ProviderError::new(format!(
            "config already exists, refusing to overwrite: {}",
            path.display()
        )));
    }
    let format = match args.format {
        Some(format) => {
            let requested = format.config_format();
            let implied = ConfigFormat::from_path(path)?;
            if requested != implied {
                return Err(ProviderError::new(format!(
                    "--format {} conflicts with the .{} extension of {}",
                    requested.label().to_ascii_lowercase(),
                    implied.extension(),
                    path.display()
                )));
            }
            requested
        }
        None => ConfigFormat::from_path(path)?,
    };
    let settings = if args.empty {
        empty_template()?
    } else {
        placeholder_template()?
    };
    store::ensure_parent_dir(path)?;
    store::save_config(path, &settings, format, &Expectation::Create)?;
    println!("created {} ({})", path.display(), format.label());
    if args.empty {
        println!(
            "next: `lll-agent --config {} providers add --id <id> --protocol <protocol>`",
            path.display()
        );
    } else {
        println!(
            "the file is a placeholder: edit `example` and `your-model-id` or add real entries with"
        );
        println!(
            "      `lll-agent --config {} providers add --id <id> --protocol <protocol> \
             --key-id primary --key-env <ENV_VAR>`",
            path.display()
        );
        println!(
            "      `lll-agent --config {} routes set --name default --candidate <id>:<model>`",
            path.display()
        );
    }
    println!(
        "then: `lll-agent --config {} config validate`",
        path.display()
    );
    Ok(())
}

fn config_show(path: &Path, args: &ShowArgs) -> Result<(), ProviderError> {
    let document = ConfigDocument::read(path)?;
    let settings = document.parse()?;
    // Every credential is replaced before anything reaches stdout.
    let redacted = store::redacted_config(&settings)?;
    print_value(&redacted, args.yaml)
}

fn config_validate(path: &Path) -> Result<(), ProviderError> {
    let (settings, document) = ConfigDocument::load(path)?;
    settings.validate()?;
    println!(
        "ok: {} ({} config, {} providers, {} routes, default route {:?})",
        path.display(),
        document.format().label(),
        settings.providers.len(),
        settings.routes.len(),
        settings.default_route
    );
    println!("note: no key was resolved; this check is offline");
    Ok(())
}

fn config_set(path: &Path, args: &ConfigSetArgs) -> Result<(), ProviderError> {
    let mut editor = Editor::open(path, &args.modify)?;
    if let Some(route) = &args.default_route {
        editor.settings.default_route = route.clone();
    }
    if let Some(version) = args.version {
        editor.settings.version = version;
    }
    editor.save()
}

fn config_import(path: &Path, args: &ImportArgs) -> Result<(), ProviderError> {
    let mut stdin = StdinUser::new();
    let bytes = stdin.read_document("configuration")?;
    let existing = ConfigDocument::read(path).ok();
    if let Some(document) = &existing {
        if document.format() == ConfigFormat::Yaml && !args.modify.rewrite_yaml {
            return Err(ProviderError::new(format!(
                "refusing to rewrite YAML config without --rewrite-yaml: \
                 reserializing would drop comments ({})",
                path.display()
            )));
        }
    }
    let incoming = ConfigFormat::sniff(&bytes);
    let settings = store::parse_config_bytes(incoming, &bytes)?;
    if !args.modify.allow_invalid {
        settings.validate()?;
    }
    let format = match &existing {
        Some(document) => document.format(),
        None => ConfigFormat::from_path(path)?,
    };
    store::ensure_parent_dir(path)?;
    let expectation = match &existing {
        Some(document) => Expectation::Replace(document.bytes().to_vec()),
        None => Expectation::Create,
    };
    store::save_config(path, &settings, format, &expectation)?;
    println!(
        "imported {} providers and {} routes into {}",
        settings.providers.len(),
        settings.routes.len(),
        path.display()
    );
    Ok(())
}

fn providers_list(path: &Path, args: &ListArgs) -> Result<(), ProviderError> {
    let document = ConfigDocument::read(path)?;
    let settings = document.parse()?;
    let redacted = store::redacted_config(&settings)?;
    let providers = redacted
        .get("providers")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    print_value(&providers, args.yaml)
}

fn providers_add(
    path: &Path,
    args: &ProviderAddArgs,
    stdin: &mut StdinUser,
) -> Result<(), ProviderError> {
    let mut editor = Editor::open(path, &args.modify)?;
    if editor
        .settings
        .providers
        .iter()
        .any(|item| item.id == args.id)
    {
        return Err(ProviderError::new(format!(
            "provider {:?} already exists; use `providers set` to change it",
            args.id
        )));
    }
    let headers = read_headers(&args.header_file, args.header_stdin, stdin)?;
    let proxy = read_proxy(args.proxy_file.as_deref(), args.proxy_stdin, stdin)?;

    let mut definition = json!({
        "id": args.id,
        "protocol": args.protocol,
        "headers": headers,
        "keys": [],
    });
    if let Some(base_url) = &args.base_url {
        definition["base_url"] = Value::String(base_url.clone());
    }
    if let Some(version) = &args.api_version {
        definition["api_version"] = Value::String(version.clone());
    }
    if let Some(proxy) = proxy {
        definition["proxy"] = proxy;
    }
    if let Some(key_id) = &args.key_id {
        let secret = args.first_key().into_json(stdin)?;
        definition["keys"] = json!([{"id": key_id, "secret": secret}]);
    }
    let provider: ProviderConfig =
        serde_json::from_value(definition).map_err(store::schema_error)?;
    editor.settings.providers.push(provider);
    editor.save()
}

fn providers_set(
    path: &Path,
    args: &ProviderSetArgs,
    stdin: &mut StdinUser,
) -> Result<(), ProviderError> {
    let mut editor = Editor::open(path, &args.modify)?;
    if args.from_stdin {
        let bytes = stdin.read_document("provider definition")?;
        let value = store::parse_value_bytes(None, &bytes)?;
        let provider: ProviderConfig =
            serde_json::from_value(value).map_err(store::schema_error)?;
        if provider.id != args.id {
            return Err(ProviderError::new(
                "--id must match the id inside the piped provider definition",
            ));
        }
        upsert_provider(&mut editor.settings, provider);
        return editor.save();
    }

    let existing = editor
        .settings
        .providers
        .iter()
        .find(|item| item.id == args.id)
        .cloned()
        .ok_or_else(|| {
            ProviderError::new(format!(
                "provider {:?} not found; create it with `providers add`",
                args.id
            ))
        })?;
    let mut definition = serde_json::to_value(&existing)
        .map_err(|_| ProviderError::new("provider could not be rendered"))?;
    if let Some(protocol) = &args.protocol {
        definition["protocol"] = Value::String(protocol.clone());
    }
    if let Some(base_url) = &args.base_url {
        definition["base_url"] = Value::String(base_url.clone());
    }
    if args.clear_base_url {
        definition["base_url"] = Value::Null;
    }
    if let Some(version) = &args.api_version {
        definition["api_version"] = Value::String(version.clone());
    }
    let headers = read_headers(&args.header_file, args.header_stdin, stdin)?;
    if !headers.is_empty() {
        // A provider with no headers may have omitted the map entirely.
        if !definition
            .get("headers")
            .map(Value::is_object)
            .unwrap_or(false)
        {
            definition["headers"] = json!({});
        }
        for (name, value) in headers {
            definition["headers"][name] = Value::String(value);
        }
    }
    if let Some(proxy) = read_proxy(args.proxy_file.as_deref(), args.proxy_stdin, stdin)? {
        definition["proxy"] = proxy;
    }
    if args.clear_proxy {
        if let Some(map) = definition.as_object_mut() {
            map.remove("proxy");
        }
    }
    let provider: ProviderConfig =
        serde_json::from_value(definition).map_err(store::schema_error)?;
    upsert_provider(&mut editor.settings, provider);
    editor.save()
}

fn providers_remove(path: &Path, args: &ProviderRemoveArgs) -> Result<(), ProviderError> {
    let mut editor = Editor::open(path, &args.modify)?;
    let before = editor.settings.providers.len();
    editor.settings.providers.retain(|item| item.id != args.id);
    if editor.settings.providers.len() == before {
        return Err(ProviderError::new(format!(
            "provider {:?} not found",
            args.id
        )));
    }
    editor.save()
}

fn providers_test(path: &Path, args: &ProviderTestArgs) -> Result<(), ProviderError> {
    if !args.confirm_cost {
        return Err(ProviderError::new(
            "`providers test` sends one real request upstream and may cost tokens; \
             re-run with --confirm-cost",
        ));
    }
    let (settings, _) = ConfigDocument::load(path)?;
    settings.validate()?;
    if !settings.providers.iter().any(|item| item.id == args.id) {
        return Err(ProviderError::new(format!(
            "provider {:?} not found",
            args.id
        )));
    }
    let model = match &args.model {
        Some(model) => model.clone(),
        None => settings
            .routes
            .values()
            .flat_map(|route| route.candidates.iter())
            .find(|candidate| candidate.provider == args.id)
            .map(|candidate| candidate.model.clone())
            .ok_or_else(|| {
                ProviderError::new("no route targets this provider; pass --model MODEL to probe it")
            })?,
    };

    let provider_id = args.id.clone();
    let probe_route: RouteConfig = serde_json::from_value(json!({
        "strategy": "ordered",
        "max_attempts": 1,
        "total_timeout_millis": 120_000,
        "cooldown_millis": 1_000,
        "max_tokens": 16,
        "candidates": [{
            "provider": provider_id,
            "model": model,
            "keys": [],
            "priority": 0,
            "weight": 1,
        }],
    }))
    .map_err(store::schema_error)?;
    let mut probe = settings.clone();
    probe.default_route = PROBE_ROUTE.to_string();
    probe.routes.insert(PROBE_ROUTE.to_string(), probe_route);

    // A connectivity probe must never execute tools or dispatch child agents.
    // Resolve credentials only for the provider the user explicitly selected.
    probe.providers.retain(|provider| provider.id == args.id);
    probe.routes.retain(|name, _| name == PROBE_ROUTE);
    let base_dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let router = ProviderRouter::new(probe, base_dir)?;
    let mut config = AgentConfig {
        model: PROBE_ROUTE.into(),
        ..AgentConfig::default()
    };
    router.apply_network(&mut config)?;
    let network = crate::NetworkClient::new(config.network.clone())
        .map_err(|_| ProviderError::new("probe network could not be configured"))?;
    let cancellation = crate::CancellationToken::default();
    let result = router
        .complete_with_context(
            &[crate::Message::user(PROBE_PROMPT)],
            &[],
            &config,
            &crate::ModelContext {
                network: Some(&network),
                cancellation: &cancellation,
            },
        )
        .map_err(|error| ProviderError::new(error.detail))?;
    println!(
        "ok: provider={} tokens={}+{}",
        args.id, result.reply.usage.prompt_tokens, result.reply.usage.completion_tokens
    );
    Ok(())
}

fn keys_add(path: &Path, args: &KeysAddArgs, stdin: &mut StdinUser) -> Result<(), ProviderError> {
    let mut editor = Editor::open(path, &args.modify)?;
    let secret = args.secret.into_json(stdin)?;
    let proxy = read_proxy(args.proxy_file.as_deref(), false, stdin)?;
    {
        let provider = editor
            .settings
            .providers
            .iter_mut()
            .find(|item| item.id == args.provider)
            .ok_or_else(|| ProviderError::new(format!("provider {:?} not found", args.provider)))?;
        if provider.keys.iter().any(|key| key.id == args.key_id) {
            return Err(ProviderError::new(format!(
                "key {:?} already exists on provider {:?}",
                args.key_id, args.provider
            )));
        }
        let mut definition = json!({
            "id": args.key_id,
            "secret": secret,
            "enabled": !args.disabled,
            "weight": args.weight,
            "max_in_flight": args.max_in_flight,
        });
        if let Some(group) = &args.rate_limit_group {
            definition["rate_limit_group"] = Value::String(group.clone());
        }
        if let Some(proxy) = proxy {
            definition["proxy"] = proxy;
        }
        let key: KeyConfig = serde_json::from_value(definition).map_err(store::schema_error)?;
        provider.keys.push(key);
    }
    editor.save()
}

fn keys_remove(path: &Path, args: &KeysRemoveArgs) -> Result<(), ProviderError> {
    let mut editor = Editor::open(path, &args.modify)?;
    {
        let provider = editor
            .settings
            .providers
            .iter_mut()
            .find(|item| item.id == args.provider)
            .ok_or_else(|| ProviderError::new(format!("provider {:?} not found", args.provider)))?;
        let before = provider.keys.len();
        provider.keys.retain(|key| key.id != args.key_id);
        if provider.keys.len() == before {
            return Err(ProviderError::new(format!(
                "key {:?} not found on provider {:?}",
                args.key_id, args.provider
            )));
        }
    }
    editor.save()
}

fn keys_toggle(path: &Path, args: &KeysToggleArgs, enabled: bool) -> Result<(), ProviderError> {
    let mut editor = Editor::open(path, &args.modify)?;
    {
        let provider = editor
            .settings
            .providers
            .iter_mut()
            .find(|item| item.id == args.provider)
            .ok_or_else(|| ProviderError::new(format!("provider {:?} not found", args.provider)))?;
        let key = provider
            .keys
            .iter_mut()
            .find(|key| key.id == args.key_id)
            .ok_or_else(|| {
                ProviderError::new(format!(
                    "key {:?} not found on provider {:?}",
                    args.key_id, args.provider
                ))
            })?;
        key.enabled = enabled;
    }
    editor.save()
}

fn routes_set(
    path: &Path,
    args: &RouteSetArgs,
    stdin: &mut StdinUser,
) -> Result<(), ProviderError> {
    let mut editor = Editor::open(path, &args.modify)?;
    if args.from_stdin {
        let bytes = stdin.read_document("route definition")?;
        let value = store::parse_value_bytes(None, &bytes)?;
        let route: RouteConfig = serde_json::from_value(value).map_err(store::schema_error)?;
        editor.settings.routes.insert(args.name.clone(), route);
        return editor.save();
    }

    let mut definition = match editor.settings.routes.get(&args.name) {
        Some(route) => serde_json::to_value(route)
            .map_err(|_| ProviderError::new("route could not be rendered"))?,
        None => json!({
            "strategy": "ordered",
            "max_attempts": 1,
            "total_timeout_millis": 120_000,
            "cooldown_millis": 30_000,
            "max_tokens": 1024,
            "candidates": [],
        }),
    };
    if let Some(strategy) = &args.strategy {
        definition["strategy"] = Value::String(strategy.clone());
    }
    if let Some(attempts) = args.max_attempts {
        definition["max_attempts"] = json!(attempts);
    }
    if let Some(timeout) = args.total_timeout_millis {
        definition["total_timeout_millis"] = json!(timeout);
    }
    if let Some(cooldown) = args.cooldown_millis {
        definition["cooldown_millis"] = json!(cooldown);
    }
    if let Some(tokens) = args.max_tokens {
        definition["max_tokens"] = json!(tokens);
    }
    if !args.candidate.is_empty() {
        let mut candidates = Vec::new();
        for raw in &args.candidate {
            candidates.push(parse_candidate(raw)?);
        }
        definition["candidates"] = Value::Array(candidates);
    }
    let route: RouteConfig = serde_json::from_value(definition).map_err(store::schema_error)?;
    editor.settings.routes.insert(args.name.clone(), route);
    editor.save()
}

fn routes_remove(path: &Path, args: &RouteRemoveArgs) -> Result<(), ProviderError> {
    let mut editor = Editor::open(path, &args.modify)?;
    if editor.settings.routes.remove(&args.name).is_none() {
        return Err(ProviderError::new(format!(
            "route {:?} not found",
            args.name
        )));
    }
    editor.save()
}

fn routes_explain(path: &Path, args: &RouteExplainArgs) -> Result<(), ProviderError> {
    let (settings, _) = ConfigDocument::load(path)?;
    let explanation = settings.explain_route(args.route.as_deref())?;
    print_value(&explanation, args.yaml)
}

fn run_command(path: &Path, args: &RunArgs, stdin: &mut StdinUser) -> Result<(), ProviderError> {
    let (settings, _) = ConfigDocument::load(path)?;
    settings.validate()?;
    let route = match &args.route {
        Some(route) => route.clone(),
        None => settings.default_route.clone(),
    };
    if route.trim().is_empty() {
        return Err(ProviderError::new(
            "no route selected: set default_route in the config or pass --route NAME",
        ));
    }
    let prompt = if args.prompt_stdin {
        stdin.read_text("prompt")?
    } else {
        args.prompt.join(" ")
    };
    if prompt.trim().is_empty() {
        return Err(ProviderError::new("prompt is empty"));
    }
    // Streaming is opt-out so a plain `run` behaves like other agent CLIs.
    let stream = !args.no_stream;
    execute_run(
        &settings,
        path,
        &route,
        &prompt,
        stream,
        args.system.as_deref(),
        args.max_steps,
    )
}

fn execute_run(
    settings: &ProvidersConfig,
    config_path: &Path,
    route: &str,
    prompt: &str,
    stream: bool,
    system: Option<&str>,
    max_steps: Option<usize>,
) -> Result<(), ProviderError> {
    let base_dir = config_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let router = ProviderRouter::new(settings.clone(), &base_dir)?;
    let mut config = AgentConfig::default();
    router.apply_network(&mut config)?;
    // The route name is the model identity; nothing guesses an upstream model here.
    config.model = route.to_string();
    if let Some(steps) = max_steps {
        config.max_steps = steps.max(1);
    }
    let model: Arc<dyn ModelClient> = Arc::new(router);
    let runtime = AgentRuntime::new(config, model, default_tools());

    let emitted = Arc::new(AtomicBool::new(false));
    let runtime = if stream {
        let flag = Arc::clone(&emitted);
        let sink: Arc<dyn Fn(ModelEvent) + Send + Sync> = Arc::new(move |event: ModelEvent| {
            if let ModelEvent::TextDelta(text) = event {
                flag.store(true, Ordering::Release);
                print!("{text}");
                let _ = io::stdout().flush();
            }
        });
        runtime.with_model_events(sink)
    } else {
        runtime
    };

    let mut agent = runtime.new_loop("lll-agent-cli", "main", 0, true);
    if let Some(system) = system {
        agent.set_system_prompt(system.to_string());
    }
    let result = agent.run(Some(prompt));

    let streamed = emitted.load(Ordering::Acquire);
    if streamed {
        println!();
    } else if !result.output.is_empty() {
        println!("{}", result.output);
    }
    eprintln!(
        "route={route} status={:?} steps={} retries={} tokens={}+{}",
        result.status,
        result.steps,
        result.retries,
        result.usage.prompt_tokens,
        result.usage.completion_tokens
    );
    match result.status {
        RunStatus::Completed => Ok(()),
        RunStatus::MaxSteps => Err(ProviderError::new("run stopped at the step limit")),
        RunStatus::Aborted => Err(ProviderError::new("run was aborted")),
        RunStatus::Error => Err(ProviderError::new(
            result.error.unwrap_or_else(|| "run failed".to_string()),
        )),
    }
}

fn default_tools() -> ToolRegistry {
    let tools = ToolRegistry::new();
    tools.register(CalculatorTool);
    tools.register(EchoTool);
    tools.register(QueryTaskTool);
    tools.register(BackgroundTaskTool);
    tools.register(SubAgentTool);
    tools
}

/// Read-modify-write guard for one configuration file.
struct Editor {
    document: ConfigDocument,
    settings: ProvidersConfig,
    allow_invalid: bool,
}

impl Editor {
    fn open(path: &Path, modify: &ModifyArgs) -> Result<Self, ProviderError> {
        let document = ConfigDocument::read(path)?;
        if document.format() == ConfigFormat::Yaml && !modify.rewrite_yaml {
            return Err(ProviderError::new(format!(
                "refusing to modify YAML config without --rewrite-yaml: \
                 reserializing would drop comments ({})",
                path.display()
            )));
        }
        let settings = document.parse()?;
        Ok(Self {
            document,
            settings,
            allow_invalid: modify.allow_invalid,
        })
    }

    fn save(&self) -> Result<(), ProviderError> {
        if !self.allow_invalid {
            self.settings.validate()?;
        }
        store::save_config(
            self.document.path(),
            &self.settings,
            self.document.format(),
            &Expectation::Replace(self.document.bytes().to_vec()),
        )?;
        println!("updated {}", self.document.path().display());
        Ok(())
    }
}

fn upsert_provider(settings: &mut ProvidersConfig, provider: ProviderConfig) {
    match settings
        .providers
        .iter_mut()
        .find(|item| item.id == provider.id)
    {
        Some(existing) => *existing = provider,
        None => settings.providers.push(provider),
    }
}

impl SecretFlags {
    fn into_json(&self, stdin: &mut StdinUser) -> Result<Value, ProviderError> {
        let chosen = usize::from(self.env.is_some())
            + usize::from(self.file.is_some())
            + usize::from(self.stdin)
            + usize::from(self.none);
        if chosen != 1 {
            return Err(ProviderError::new(
                "exactly one secret source is required: --env NAME, --file PATH, --stdin or --none",
            ));
        }
        if let Some(name) = &self.env {
            if name.trim().is_empty() {
                return Err(ProviderError::new(
                    "--env needs an environment variable name",
                ));
            }
            return Ok(json!({"source": "env", "name": name}));
        }
        if let Some(path) = &self.file {
            return Ok(json!({"source": "file", "path": path}));
        }
        if self.none {
            return Ok(json!({"source": "none"}));
        }
        let secret = stdin.read_text("key secret")?;
        eprintln!("note: the key is stored inline in the config file (mode 0600)");
        Ok(json!({"source": "inline", "value": secret}))
    }
}

/// One-shot stdin reader: a command may consume stdin once, and never from a terminal.
struct StdinUser {
    used: bool,
}

impl StdinUser {
    fn new() -> Self {
        Self { used: false }
    }

    fn claim(&mut self, what: &str) -> Result<(), ProviderError> {
        if self.used {
            return Err(ProviderError::new(
                "stdin can only be read once per command",
            ));
        }
        self.used = true;
        if io::stdin().is_terminal() {
            return Err(ProviderError::new(format!(
                "refusing to read {what} from an interactive terminal; pipe it instead"
            )));
        }
        Ok(())
    }

    fn read_text(&mut self, what: &str) -> Result<String, ProviderError> {
        self.claim(what)?;
        let mut bytes = Vec::new();
        io::stdin()
            .take((store::MAX_CONFIG_BYTES as u64).saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| ProviderError::new(format!("{what} could not be read")))?;
        if bytes.len() > store::MAX_CONFIG_BYTES {
            return Err(ProviderError::new(format!(
                "{what} is larger than {} bytes",
                store::MAX_CONFIG_BYTES
            )));
        }
        // Only the trailing newline added by a shell is trimmed; spaces may be meaningful.
        while matches!(bytes.last(), Some(b'\n') | Some(b'\r')) {
            bytes.pop();
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| ProviderError::new(format!("{what} is not valid UTF-8")))?;
        if text.is_empty() {
            return Err(ProviderError::new(format!("{what} from stdin is empty")));
        }
        Ok(text)
    }

    fn read_document(&mut self, what: &str) -> Result<Vec<u8>, ProviderError> {
        self.claim(what)?;
        let mut bytes = Vec::new();
        io::stdin()
            .take((store::MAX_CONFIG_BYTES as u64).saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| ProviderError::new(format!("{what} could not be read")))?;
        if bytes.len() > store::MAX_CONFIG_BYTES {
            return Err(ProviderError::new(format!(
                "{what} is larger than {} bytes",
                store::MAX_CONFIG_BYTES
            )));
        }
        Ok(bytes)
    }
}

fn read_input_file(path: &Path) -> Result<Vec<u8>, ProviderError> {
    let metadata = fs::metadata(path)
        .map_err(|_| ProviderError::new("configuration input file cannot be inspected"))?;
    if !metadata.is_file() || metadata.len() > store::MAX_CONFIG_BYTES as u64 {
        return Err(ProviderError::new(
            "configuration input must be a regular file no larger than 1 MiB",
        ));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(|_| ProviderError::new("configuration input file cannot be opened"))?
        .take(store::MAX_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ProviderError::new("configuration input file cannot be read"))?;
    if bytes.len() > store::MAX_CONFIG_BYTES {
        return Err(ProviderError::new(
            "configuration input is larger than 1 MiB",
        ));
    }
    Ok(bytes)
}

fn read_headers(
    files: &[PathBuf],
    from_stdin: bool,
    stdin: &mut StdinUser,
) -> Result<BTreeMap<String, String>, ProviderError> {
    let mut headers = BTreeMap::new();
    for path in files {
        warn_if_readable(path);
        let bytes = read_input_file(path)?;
        headers.extend(parse_headers(&bytes)?);
    }
    if from_stdin {
        let bytes = stdin.read_document("header map")?;
        headers.extend(parse_headers(&bytes)?);
    }
    Ok(headers)
}

fn parse_headers(bytes: &[u8]) -> Result<BTreeMap<String, String>, ProviderError> {
    let value = store::parse_value_bytes(None, bytes)?;
    serde_json::from_value::<BTreeMap<String, String>>(value).map_err(|_| {
        ProviderError::new("header input must be an object mapping names to string values")
    })
}

fn read_proxy(
    file: Option<&Path>,
    from_stdin: bool,
    stdin: &mut StdinUser,
) -> Result<Option<Value>, ProviderError> {
    let bytes = match (file, from_stdin) {
        (Some(path), false) => {
            warn_if_readable(path);
            Some(read_input_file(path)?)
        }
        (None, true) => Some(stdin.read_document("proxy route")?),
        (None, false) => None,
        (Some(_), true) => {
            return Err(ProviderError::new(
                "choose either --proxy-file or --proxy-stdin, not both",
            ))
        }
    };
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    let value = store::parse_value_bytes(None, &bytes)?;
    serde_json::from_value::<ProxyRoute>(value.clone()).map_err(|_| {
        ProviderError::new(
            "proxy route must look like {\"mode\":\"proxy\",\"url\":\"socks5h://host:port\"} \
             or {\"mode\":\"direct\"}",
        )
    })?;
    Ok(Some(value))
}

#[cfg(unix)]
fn warn_if_readable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    if let Ok(metadata) = fs::metadata(path) {
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            eprintln!(
                "warning: {} is readable by other users (mode {mode:03o}); consider chmod 600",
                path.display()
            );
        }
    }
}

#[cfg(not(unix))]
fn warn_if_readable(_path: &Path) {}

fn parse_candidate(raw: &str) -> Result<Value, ProviderError> {
    let mut parts = raw.trim().splitn(5, ':');
    let provider = parts.next().unwrap_or_default().trim().to_string();
    let model = parts.next().unwrap_or_default().trim().to_string();
    if provider.is_empty() || model.is_empty() {
        return Err(ProviderError::new(
            "--candidate must look like provider:model[:priority[:weight[:keys=k1,k2]]]",
        ));
    }
    let priority = match parts.next() {
        Some(text) if !text.trim().is_empty() => parse_number(text, "candidate priority")?,
        _ => 0,
    };
    let weight = match parts.next() {
        Some(text) if !text.trim().is_empty() => parse_number(text, "candidate weight")?,
        _ => 1,
    };
    let keys = match parts.next() {
        Some(rest) => {
            let rest = rest.trim();
            let Some(list) = rest.strip_prefix("keys=") else {
                return Err(ProviderError::new(
                    "the fifth candidate field must be a key selector like keys=k1,k2",
                ));
            };
            list.split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect::<Vec<String>>()
        }
        None => Vec::new(),
    };
    Ok(json!({
        "provider": provider,
        "model": model,
        "keys": keys,
        "priority": priority,
        "weight": weight,
    }))
}

fn parse_number<T>(text: &str, what: &str) -> Result<T, ProviderError>
where
    T: std::str::FromStr,
{
    text.trim()
        .parse::<T>()
        .map_err(|_| ProviderError::new(format!("{what} must be a whole number")))
}

fn placeholder_template() -> Result<ProvidersConfig, ProviderError> {
    serde_json::from_value(json!({
        "version": 1,
        "default_route": "default",
        "providers": [{
            "id": "example",
            "protocol": "openai_chat",
            "base_url": "https://api.example.invalid/v1",
            "headers": {},
            "keys": [{
                "id": "primary",
                "secret": {"source": "env", "name": "EXAMPLE_API_KEY"},
                "enabled": true,
                "weight": 1,
                "max_in_flight": 4,
            }],
        }],
        "routes": {
            "default": {
                "strategy": "ordered",
                "max_attempts": 2,
                "total_timeout_millis": 120_000,
                "cooldown_millis": 30_000,
                "max_tokens": 1024,
                "candidates": [{
                    "provider": "example",
                    "model": "your-model-id",
                    "keys": [],
                    "priority": 0,
                    "weight": 1,
                }],
            },
        },
        "network": {},
    }))
    .map_err(store::schema_error)
}

fn empty_template() -> Result<ProvidersConfig, ProviderError> {
    serde_json::from_value(json!({
        "version": 1,
        "default_route": "",
        "providers": [],
        "routes": {},
        "network": {},
    }))
    .map_err(store::schema_error)
}

fn print_value(value: &Value, yaml: bool) -> Result<(), ProviderError> {
    if yaml {
        let text = serde_yaml_ng::to_string(value)
            .map_err(|_| ProviderError::new("value could not be rendered as YAML"))?;
        print!("{text}");
        let _ = io::stdout().flush();
    } else {
        let text = serde_json::to_string_pretty(value)
            .map_err(|_| ProviderError::new("value could not be rendered as JSON"))?;
        println!("{text}");
    }
    Ok(())
}

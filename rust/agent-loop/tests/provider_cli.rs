//! End-to-end tests for the `lll-agent` binary.
//!
//! Every test drives the real executable through `CARGO_BIN_EXE_lll-agent` and stays
//! offline: no test resolves a key or opens a socket. Network behaviour is only checked
//! negatively, by proving `providers test` refuses to run without `--confirm-cost`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Path of the binary under test, injected by Cargo for integration tests.
const BIN: &str = env!("CARGO_BIN_EXE_lll-agent");

/// Environment variable name used by fixtures; it is deliberately never set.
const MISSING_ENV: &str = "LLL_AGENT_TEST_MISSING_KEY";

struct Sandbox {
    dir: PathBuf,
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "lll-agent-cli-{tag}-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        fs::create_dir_all(&dir).expect("sandbox");
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn command(args: &[&str]) -> Command {
    let mut command = Command::new(BIN);
    command.args(args);
    command.env_remove(MISSING_ENV);
    command
}

fn run(args: &[&str]) -> Output {
    command(args).output().expect("binary runs")
}

fn run_stdin(args: &[&str], input: &[u8]) -> Output {
    let mut child = command(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("binary spawns");
    {
        let mut stdin = child.stdin.take().expect("stdin pipe");
        stdin.write_all(input).expect("stdin write");
    }
    child.wait_with_output().expect("binary finishes")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_ok(output: &Output) {
    assert!(
        output.status.success(),
        "expected success, got {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        stdout(output),
        stderr(output)
    );
}

fn assert_failed(output: &Output, needle: &str) {
    assert!(
        !output.status.success(),
        "expected failure, got success\nstdout:\n{}",
        stdout(output)
    );
    let combined = format!("{}{}", stdout(output), stderr(output));
    assert!(
        combined.contains(needle),
        "expected {needle:?} in output:\n{combined}"
    );
}

fn read_config(path: &Path) -> serde_json::Value {
    let text = fs::read_to_string(path).expect("config readable");
    serde_json::from_str(&text).expect("config is JSON")
}

#[test]
fn init_writes_a_private_file_and_never_overwrites() {
    let sandbox = Sandbox::new("init");
    let path = sandbox.path("providers.json");
    let output = run(&[
        "--config",
        path.to_str().expect("path"),
        "config",
        "init",
    ]);
    assert_ok(&output);
    assert!(path.is_file(), "config file was not created");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "unexpected mode {mode:03o}");
    }

    let before = fs::read(&path).expect("readable");
    let output = run(&[
        "--config",
        path.to_str().expect("path"),
        "config",
        "init",
    ]);
    assert_failed(&output, "refusing to overwrite");
    assert_eq!(before, fs::read(&path).expect("readable"));
}

#[test]
fn offline_commands_need_no_key_and_touch_no_network() {
    let sandbox = Sandbox::new("offline");
    let path = sandbox.path("providers.json");
    assert_ok(&run(&[
        "--config",
        path.to_str().expect("path"),
        "config",
        "init",
    ]));

    let config = path.to_str().expect("path").to_string();
    // The template references a key by name; nothing resolves it.
    assert_ok(&run(&["--config", &config, "config", "validate"]));

    let explain = run(&[
        "--config",
        &config,
        "routes",
        "explain",
        "--route",
        "default",
    ]);
    assert_ok(&explain);
    let text = stdout(&explain);
    assert!(
        text.contains("default"),
        "explain output did not mention the route: {text}"
    );
    assert!(
        !text.contains(MISSING_ENV),
        "explain resolved or echoed a key reference: {text}"
    );

    assert_ok(&run(&["--config", &config, "providers", "list"]));
    assert_ok(&run(&["--config", &config, "config", "show"]));
}

#[test]
fn json_and_yaml_carry_the_same_configuration() {
    let sandbox = Sandbox::new("formats");
    let json = sandbox.path("providers.json");
    let yaml = sandbox.path("providers.yaml");
    assert_ok(&run(&[
        "--config",
        json.to_str().expect("path"),
        "config",
        "init",
    ]));
    assert_ok(&run(&[
        "--config",
        yaml.to_str().expect("path"),
        "config",
        "init",
    ]));

    let from_json = run(&[
        "--config",
        json.to_str().expect("path"),
        "providers",
        "list",
    ]);
    let from_yaml = run(&[
        "--config",
        yaml.to_str().expect("path"),
        "providers",
        "list",
    ]);
    assert_ok(&from_json);
    assert_ok(&from_yaml);
    assert_eq!(stdout(&from_json), stdout(&from_yaml));
}

#[test]
fn add_set_remove_round_trip_persists() {
    let sandbox = Sandbox::new("edit");
    let path = sandbox.path("providers.json");
    assert_ok(&run(&[
        "--config",
        path.to_str().expect("path"),
        "config",
        "init",
        "--empty",
    ]));
    let config = path.to_str().expect("path").to_string();

    // A staged edit is allowed to be temporarily invalid.
    assert_ok(&run(&[
        "--config",
        &config,
        "providers",
        "add",
        "--id",
        "alpha",
        "--protocol",
        "openai_chat",
        "--base-url",
        "https://alpha.invalid/v1",
        "--key-id",
        "primary",
        "--key-env",
        MISSING_ENV,
        "--allow-invalid",
    ]));
    assert_ok(&run(&[
        "--config",
        &config,
        "keys",
        "add",
        "--provider",
        "alpha",
        "--key-id",
        "secondary",
        "--env",
        MISSING_ENV,
        "--weight",
        "3",
        "--allow-invalid",
    ]));
    assert_ok(&run(&[
        "--config",
        &config,
        "routes",
        "set",
        "--name",
        "default",
        "--strategy",
        "ordered",
        "--max-attempts",
        "2",
        "--candidate",
        "alpha:alpha-small",
        "--allow-invalid",
    ]));
    assert_ok(&run(&[
        "--config",
        &config,
        "config",
        "set",
        "--default-route",
        "default",
    ]));
    // Now the staged edits must be valid on their own.
    assert_ok(&run(&["--config", &config, "config", "validate"]));

    let stored = read_config(&path);
    let provider = &stored["providers"][0];
    assert_eq!(provider["id"], "alpha");
    assert_eq!(provider["protocol"], "openai_chat");
    assert_eq!(provider["base_url"], "https://alpha.invalid/v1");
    assert_eq!(provider["keys"].as_array().expect("keys").len(), 2);
    assert_eq!(provider["keys"][1]["id"], "secondary");
    assert_eq!(provider["keys"][1]["weight"], 3);
    assert_eq!(provider["keys"][1]["secret"]["source"], "env");
    assert_eq!(stored["default_route"], "default");
    assert_eq!(
        stored["routes"]["default"]["candidates"][0]["model"],
        "alpha-small"
    );

    assert_ok(&run(&[
        "--config",
        &config,
        "keys",
        "disable",
        "--provider",
        "alpha",
        "--key-id",
        "secondary",
        "--allow-invalid",
    ]));
    assert_eq!(read_config(&path)["providers"][0]["keys"][1]["enabled"], false);

    assert_ok(&run(&[
        "--config",
        &config,
        "keys",
        "remove",
        "--provider",
        "alpha",
        "--key-id",
        "secondary",
        "--allow-invalid",
    ]));
    assert_eq!(
        read_config(&path)["providers"][0]["keys"]
            .as_array()
            .expect("keys")
            .len(),
        1
    );

    assert_ok(&run(&[
        "--config",
        &config,
        "providers",
        "remove",
        "--id",
        "alpha",
        "--allow-invalid",
    ]));
    assert_eq!(
        read_config(&path)["providers"]
            .as_array()
            .expect("providers")
            .len(),
        0
    );
}

#[test]
fn invalid_import_leaves_the_existing_file_untouched() {
    let sandbox = Sandbox::new("corrupt");
    let path = sandbox.path("providers.json");
    assert_ok(&run(&[
        "--config",
        path.to_str().expect("path"),
        "config",
        "init",
    ]));
    let before = fs::read(&path).expect("readable");

    let output = run_stdin(
        &["--config", path.to_str().expect("path"), "config", "import"],
        b"{\"version\": 1, \"providers\": [}",
    );
    assert_failed(&output, "invalid JSON config document");
    assert_eq!(before, fs::read(&path).expect("readable"));

    // A schema violation is rejected as well.
    let output = run_stdin(
        &["--config", path.to_str().expect("path"), "config", "import"],
        b"{\"version\": 1, \"providers\": [], \"routes\": {}, \"network\": {}, \"bogus\": 1}",
    );
    assert_failed(&output, "unknown field");
    assert_eq!(before, fs::read(&path).expect("readable"));
}

#[test]
fn duplicate_keys_and_over_deep_documents_are_rejected() {
    let sandbox = Sandbox::new("bounds");
    let path = sandbox.path("providers.json");
    assert_ok(&run(&[
        "--config",
        path.to_str().expect("path"),
        "config",
        "init",
    ]));

    let duplicate = run_stdin(
        &["--config", path.to_str().expect("path"), "config", "import"],
        b"{\"version\": 1, \"version\": 2}",
    );
    assert_failed(&duplicate, "duplicate key");

    let mut deep = Vec::new();
    for _ in 0..80 {
        deep.extend_from_slice(b"{\"a\":");
    }
    deep.extend_from_slice(b"1");
    for _ in 0..80 {
        deep.push(b'}');
    }
    let output = run_stdin(
        &["--config", path.to_str().expect("path"), "config", "import"],
        &deep,
    );
    assert_failed(&output, "nesting");
}

#[test]
fn show_and_list_redact_every_credential() {
    let sandbox = Sandbox::new("redact");
    let path = sandbox.path("providers.json");
    let document = serde_json::json!({
        "version": 1,
        "default_route": "default",
        "providers": [{
            "id": "alpha",
            "protocol": "anthropic",
            "base_url": "https://alpha.invalid/v1",
            "headers": {
                "x-api-key": "sk-custom-header-secret",
                "Content-Type": "application/json"
            },
            "proxy": {
                "mode": "proxy",
                "url": "socks5h://user:pass@proxy.invalid:1080",
                "username": "proxy-user",
                "password": "proxy-password"
            },
            "keys": [{
                "id": "primary",
                "secret": {"source": "inline", "value": "sk-inline-secret-value"},
                "enabled": true,
                "weight": 1,
                "max_in_flight": 2
            }]
        }],
        "routes": {
            "default": {
                "strategy": "ordered",
                "max_attempts": 1,
                "total_timeout_millis": 60000,
                "cooldown_millis": 1000,
                "max_tokens": 128,
                "candidates": [{
                    "provider": "alpha",
                    "model": "alpha-model",
                    "keys": ["primary"],
                    "priority": 0,
                    "weight": 1
                }]
            }
        },
        "network": {}
    });
    fs::write(&path, serde_json::to_vec_pretty(&document).expect("json"))
        .expect("write config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");
    }

    let config = path.to_str().expect("path").to_string();
    for args in [
        vec!["--config", config.as_str(), "config", "show"],
        vec!["--config", config.as_str(), "providers", "list"],
        vec!["--config", config.as_str(), "routes", "explain"],
    ] {
        let output = run(&args);
        assert_ok(&output);
        let text = stdout(&output);
        for secret in [
            "sk-custom-header-secret",
            "sk-inline-secret-value",
            "proxy-password",
            "proxy-user",
            "user:pass",
        ] {
            assert!(
                !text.contains(secret),
                "{args:?} leaked {secret:?}:\n{text}"
            );
        }
    }

    // Route key selectors are harmless and stay readable.
    let explain = run(&["--config", &config, "routes", "explain"]);
    assert_ok(&explain);
    assert!(
        stdout(&explain).contains("default"),
        "explain output looks empty: {}",
        stdout(&explain)
    );
}

#[test]
fn yaml_modification_requires_the_rewrite_flag() {
    let sandbox = Sandbox::new("yaml");
    let path = sandbox.path("providers.yaml");
    assert_ok(&run(&[
        "--config",
        path.to_str().expect("path"),
        "config",
        "init",
    ]));
    let before = fs::read(&path).expect("readable");
    let config = path.to_str().expect("path").to_string();

    let refused = run(&[
        "--config",
        &config,
        "providers",
        "remove",
        "--id",
        "example",
        "--allow-invalid",
    ]);
    assert_failed(&refused, "--rewrite-yaml");
    assert_eq!(before, fs::read(&path).expect("readable"));

    assert_ok(&run(&[
        "--config",
        &config,
        "providers",
        "remove",
        "--id",
        "example",
        "--rewrite-yaml",
        "--allow-invalid",
    ]));
    assert_ne!(before, fs::read(&path).expect("readable"));
    assert_ok(&run(&["--config", &config, "providers", "list"]));
}

#[test]
fn inline_secrets_come_from_stdin_never_from_argv() {
    let sandbox = Sandbox::new("secret");
    let path = sandbox.path("providers.json");
    assert_ok(&run(&[
        "--config",
        path.to_str().expect("path"),
        "config",
        "init",
        "--empty",
    ]));
    let config = path.to_str().expect("path").to_string();

    assert_ok(&run_stdin(
        &[
            "--config",
            &config,
            "providers",
            "add",
            "--id",
            "alpha",
            "--protocol",
            "openai_chat",
            "--key-id",
            "primary",
            "--key-stdin",
            "--allow-invalid",
        ],
        b"sk-stdin-only-secret\n",
    ));
    // Only the shell's trailing newline is trimmed.
    assert_eq!(
        read_config(&path)["providers"][0]["keys"][0]["secret"]["value"],
        "sk-stdin-only-secret"
    );

    // There is no argv flag that accepts a raw secret.
    let refused = run(&[
        "--config",
        &config,
        "keys",
        "add",
        "--provider",
        "alpha",
        "--key-id",
        "other",
        "--value",
        "sk-argv-secret",
    ]);
    assert!(
        !refused.status.success(),
        "the CLI accepted a raw secret on argv"
    );
    assert!(!stdout(&refused).contains("sk-argv-secret"));
    assert!(!stderr(&refused).contains("sk-argv-secret"));

    // `show` still hides the inline value.
    let shown = run(&["--config", &config, "config", "show"]);
    assert_ok(&shown);
    assert!(
        !stdout(&shown).contains("sk-stdin-only-secret"),
        "show leaked the inline secret"
    );
}

#[cfg(unix)]
#[test]
fn inline_secret_with_loose_permissions_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = Sandbox::new("perms");
    let path = sandbox.path("providers.json");
    assert_ok(&run(&[
        "--config",
        path.to_str().expect("path"),
        "config",
        "init",
        "--empty",
    ]));
    let config = path.to_str().expect("path").to_string();
    assert_ok(&run_stdin(
        &[
            "--config",
            &config,
            "providers",
            "add",
            "--id",
            "alpha",
            "--protocol",
            "openai_chat",
            "--key-id",
            "primary",
            "--key-stdin",
            "--allow-invalid",
        ],
        b"sk-loose-secret",
    ));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod");

    assert_failed(
        &run(&["--config", &config, "config", "validate"]),
        "readable by other users",
    );

    // Any successful edit rewrites the file with private permissions again.
    assert_ok(&run(&[
        "--config",
        &config,
        "config",
        "set",
        "--default-route",
        "",
        "--allow-invalid",
    ]));
    let mode = fs::metadata(&path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "unexpected mode {mode:03o}");
}

#[test]
fn provider_test_refuses_without_confirmation() {
    let sandbox = Sandbox::new("probe");
    let path = sandbox.path("providers.json");
    assert_ok(&run(&[
        "--config",
        path.to_str().expect("path"),
        "config",
        "init",
    ]));
    assert_failed(
        &run(&[
            "--config",
            path.to_str().expect("path"),
            "providers",
            "test",
            "--id",
            "example",
        ]),
        "--confirm-cost",
    );
}

#[test]
fn shipped_examples_match_the_schema() {
    use lll_agent_loop::providers::store::{parse_config_bytes, ConfigFormat};

    let json = include_str!("../examples/providers.json");
    let yaml = include_str!("../examples/providers.yaml");
    let from_json = parse_config_bytes(ConfigFormat::Json, json.as_bytes())
        .expect("examples/providers.json must match the schema");
    let from_yaml = parse_config_bytes(ConfigFormat::Yaml, yaml.as_bytes())
        .expect("examples/providers.yaml must match the schema");
    assert_eq!(from_json.providers.len(), from_yaml.providers.len());
    assert_eq!(from_json.routes.len(), from_yaml.routes.len());
    assert_eq!(from_json.default_route, from_yaml.default_route);
}

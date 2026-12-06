//! Subprocess tests for the real `lll-agent` binary. Every child runs with a
//! private throwaway home (Unix) plus poisoned XDG, known-folder and
//! system-temp locations that must never be used or created.

use serde_json::Value;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

// `Path` only appears in the Unix sandbox helpers below; on Windows the bare
// import is unused and `-D warnings` turns that into a build failure.
#[cfg(unix)]
use std::path::Path;

/// Fixed fake credential: no code path may echo it back.
const CANARY: &str = "test-secret-must-never-appear";

/// Poisoned locations that must never be consulted nor created.
#[cfg(unix)]
const POISON_VARS: [&str; 6] = [
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "LOCALAPPDATA",
    "TMPDIR",
    "TMP",
    "TEMP",
];

#[cfg(unix)]
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("list {}: {error}", dir.display()))
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Compare a reported path with an expected one, canonicalizing both sides so
/// symlinked temp roots (`/var` vs `/private/var`) compare equal.
#[cfg(unix)]
fn assert_same_path(report: &Value, key: &str, expected: &Path) {
    let actual = PathBuf::from(report[key].as_str().expect("path in report"));
    let normalized = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    assert_eq!(
        normalized(&actual),
        normalized(expected),
        "unexpected {key}"
    );
}

fn parse_json(output: &Output) -> Value {
    let text = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!text.contains(CANARY) && !stderr.contains(CANARY));
    assert!(!text.contains('\u{1b}'), "no ANSI escapes when redirected");
    serde_json::from_str(&text).expect("JSON report on stdout")
}

/// Per-test sandbox: private home, private working directory, poison root.
struct Sandbox {
    home: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("temporary home");
        fs::create_dir_all(home.path().join("cwd")).expect("temporary cwd");
        Self { home }
    }

    /// Private home directory the child inherits as `HOME`.
    #[cfg(unix)]
    fn home(&self) -> &Path {
        self.home.path()
    }

    /// Application root the CLI must use: `<home>/.lllwa`.
    fn root(&self) -> PathBuf {
        self.home.path().join(".lllwa")
    }

    /// Child working directory; must stay empty after a rejected run.
    #[cfg(unix)]
    fn cwd(&self) -> PathBuf {
        self.home.path().join("cwd")
    }

    /// One missing poison root shared by all poisoned variables.
    #[cfg(unix)]
    fn poison(&self) -> PathBuf {
        self.home.path().join("poisoned")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_lll-agent"));
        command
            .args(args)
            .env("LLL_AGENT_API_KEY", CANARY)
            .env("OPENAI_API_KEY", CANARY);
        // On Windows the known-folder home is kept: faking HOME there would only
        // pretend a location the CLI cannot use anyway.
        #[cfg(unix)]
        {
            command
                .env("HOME", self.home.path())
                .current_dir(self.cwd());
            for name in POISON_VARS {
                command.env(name, self.poison());
            }
        }
        command
    }

    /// Run the child; the sandbox outlives it for every caller.
    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run CLI")
    }

    fn report(&self, args: &[&str]) -> Value {
        let output = self.run(args);
        let report = parse_json(&output);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "CLI failed: {stderr}");
        assert_eq!(report["success"], true);
        assert_eq!(report["preview"], true);
        report
    }
}

/// Spawn the real binary once with a throwaway private home.
fn cli(args: &[&str]) -> Output {
    Sandbox::new().run(args)
}

fn json(args: &[&str]) -> Value {
    Sandbox::new().report(args)
}

#[test]
fn version_and_help_are_honest_and_create_no_app_root() {
    let sandbox = Sandbox::new();
    let version = sandbox.run(&["--version"]);
    let text = String::from_utf8(version.stdout).unwrap();
    assert!(version.status.success());
    assert_eq!(
        text.trim(),
        concat!("lll-agent ", env!("CARGO_PKG_VERSION"))
    );
    let help = sandbox.run(&["--help"]);
    let text = String::from_utf8(help.stdout).unwrap();
    assert!(help.status.success());
    assert!(text.contains("preview") && text.contains("No model calls"));
    assert!(text.contains("doctor") && text.contains("demo"));
    assert!(!sandbox.root().exists(), "no app root may be created");
    #[cfg(unix)]
    assert_eq!(entries(sandbox.home()), vec!["cwd"]);
}

#[test]
fn unknown_commands_and_decisions_fail_without_dumping_credentials() {
    let bad = [
        &["chat"][..],
        &["demo", "--decision", "yes"],
        &["doctor", "--unknown"],
    ];
    for args in bad {
        let output = cli(args);
        let out = String::from_utf8_lossy(&output.stdout);
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(!out.contains(CANARY) && !err.contains(CANARY));
    }
}

#[test]
fn doctor_checks_real_sqlite_without_network_or_configuration() {
    let report = json(&["doctor", "--json"]);
    assert_eq!(report["schema"], 1);
    assert_eq!(report["storage_check"], "passed");
    assert_eq!(report["network_checked"], false);
    assert_eq!(report["model_available"], false);
    assert!(report["target"].as_str().unwrap().contains('-'));
}

#[cfg(unix)]
#[test]
fn doctor_reports_app_paths_and_ignores_poisoned_system_temp() {
    let sandbox = Sandbox::new();
    let report = sandbox.report(&["doctor", "--json"]);
    let root = sandbox.root();
    assert_same_path(&report, "app_home", &root);
    assert_same_path(&report, "config_dir", &root);
    assert_same_path(&report, "data_dir", &root);
    assert_same_path(&report, "resources_dir", &root.join("resources"));
    assert_same_path(&report, "temp_dir", &root.join("tmp"));
    assert!(root.join("resources").is_dir() && root.join("tmp").is_dir());
    assert_eq!(entries(&root), vec!["resources", "tmp"]);
    // The scratch directory is dropped again and TMPDIR/TMP/TEMP are ignored.
    assert!(entries(&root.join("tmp")).is_empty(), "scratch left behind");
    assert!(report["temp_dir"].as_str().unwrap().ends_with(".lllwa/tmp"));
    assert!(!sandbox.poison().exists(), "fallback location was created");
}

#[cfg(unix)]
#[test]
fn existing_app_root_config_is_preserved_by_doctor_and_demo() {
    let sandbox = Sandbox::new();
    let root = sandbox.root();
    let config = root.join("config.toml");
    let contents = b"# user configuration\nkeep = true\n";
    fs::create_dir_all(&root).unwrap();
    fs::write(&config, contents).unwrap();
    sandbox.report(&["doctor", "--json"]);
    sandbox.report(&[
        "demo",
        "--route",
        "parent",
        "--decision",
        "approve",
        "--json",
    ]);
    assert_eq!(
        fs::read(&config).unwrap(),
        contents.as_slice(),
        "no migration"
    );
    assert_eq!(entries(&root), vec!["config.toml", "resources", "tmp"]);
    assert!(entries(&root.join("tmp")).is_empty(), "scratch left behind");
}

#[cfg(unix)]
#[test]
fn blocked_app_root_fails_doctor_and_demo_without_fallback() {
    let sandbox = Sandbox::new();
    let root = sandbox.root();
    fs::write(&root, b"blocking file").unwrap();
    let doctor = sandbox.run(&["doctor", "--json"]);
    let report = parse_json(&doctor);
    assert!(!doctor.status.success());
    assert_eq!(report["success"], false, "doctor must not claim success");
    assert_eq!(report["storage_check"], "failed");
    let demo = sandbox.run(&["demo", "--decision", "approve", "--json"]);
    let stderr = String::from_utf8_lossy(&demo.stderr);
    assert!(!demo.status.success() && demo.stdout.is_empty());
    assert!(stderr.contains("agent home storage unavailable"));
    assert!(!stderr.contains(CANARY));
    assert_eq!(fs::read(&root).unwrap(), b"blocking file".as_slice());
    assert!(!root.join("resources").exists() && !root.join("tmp").exists());
    assert!(!sandbox.poison().exists(), "fallback location was created");
    assert_eq!(entries(sandbox.home()), vec![".lllwa", "cwd"]);
}

#[cfg(unix)]
#[test]
fn relative_home_is_rejected_without_writing_to_the_cwd() {
    let sandbox = Sandbox::new();
    let mut command = Command::new(env!("CARGO_BIN_EXE_lll-agent"));
    command
        .args(["doctor", "--json"])
        .env("LLL_AGENT_API_KEY", CANARY)
        .env("XDG_CONFIG_HOME", sandbox.poison())
        .env("HOME", "relative/lllwa-home")
        .current_dir(sandbox.cwd());
    let output = command.output().expect("run CLI");
    let report = parse_json(&output);
    assert!(!output.status.success());
    for key in [
        "app_home",
        "config_dir",
        "data_dir",
        "resources_dir",
        "temp_dir",
    ] {
        assert!(report[key].is_null(), "{key} must be null without a home");
    }
    assert!(entries(&sandbox.cwd()).is_empty(), "nothing written to cwd");
    assert!(!sandbox.home().join("relative").exists());
}

#[test]
fn demo_exercises_all_approval_routes_and_final_decisions() {
    for route in ["root", "parent", "fallback"] {
        for (decision, status, count) in [
            ("approve", "succeeded", 1),
            ("deny", "approval_denied", 0),
            ("unavailable", "approval_unavailable", 0),
        ] {
            let report = json(&["demo", "--route", route, "--decision", decision, "--json"]);
            assert_eq!(report["schema"], 1);
            assert_eq!(report["reply_status"], status);
            assert_eq!(report["handler_executions"], count);
            assert_eq!(report["history_events"], 1);
            assert_eq!(report["network_used"], false);
            let expected_route =
                if route == "fallback" || (route == "parent" && decision == "unavailable") {
                    "user_fallback"
                } else if route == "root" {
                    "user"
                } else {
                    "parent"
                };
            assert_eq!(report["approval_route"], expected_route);
        }
    }
}

#[test]
fn plain_text_commands_work_when_output_is_redirected() {
    for args in [&["doctor"][..], &["demo", "--decision", "deny"]] {
        let output = cli(args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "CLI failed: {stderr}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("preview"));
        assert!(!text.contains(CANARY));
        assert!(!text.contains('\u{1b}'));
    }
}

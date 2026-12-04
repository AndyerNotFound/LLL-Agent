use serde_json::Value;
use std::process::{Command, Output};

fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lll-agent"))
        .args(args)
        .env("LLL_AGENT_API_KEY", "test-secret-must-never-appear")
        .env("OPENAI_API_KEY", "test-secret-must-never-appear")
        .output()
        .expect("run CLI")
}

fn json(args: &[&str]) -> Value {
    let output = cli(args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("test-secret-must-never-appear"));
    assert!(!text.contains('\u{001b}'));
    let report: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(report["success"], true);
    assert_eq!(report["preview"], true);
    report
}

#[test]
fn version_and_help_are_honest_about_preview_scope() {
    let output = cli(&["--version"]);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        concat!("lll-agent ", env!("CARGO_PKG_VERSION"))
    );
    let output = cli(&["--help"]);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("preview") && text.contains("No model calls"));
    assert!(text.contains("doctor") && text.contains("demo"));
}

#[test]
fn unknown_commands_and_decisions_fail_without_dumping_credentials() {
    for args in [
        &["chat"][..],
        &["demo", "--decision", "yes"],
        &["doctor", "--unknown"],
    ] {
        let output = cli(args);
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("test-secret-must-never-appear"));
    }
}

#[test]
fn doctor_checks_real_sqlite_without_network_or_configuration() {
    let report = json(&["doctor", "--json"]);
    assert_eq!(report["storage_check"], "passed");
    assert_eq!(report["network_checked"], false);
    assert_eq!(report["model_available"], false);
    assert!(report["target"].as_str().unwrap().contains('-'));
}

#[test]
fn doctor_reports_unwritable_temp_storage_without_panicking() {
    let parent = tempfile::tempdir().unwrap();
    let nonexistent = parent.path().join("missing").join("temp");
    let output = Command::new(env!("CARGO_BIN_EXE_lll-agent"))
        .args(["doctor", "--json"])
        .env("TMPDIR", &nonexistent)
        .env("TMP", &nonexistent)
        .env("TEMP", &nonexistent)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["success"], false);
    assert_eq!(report["storage_check"], "failed");
    assert!(!nonexistent.exists());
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
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("preview"));
        assert!(!text.contains('\u{001b}'));
    }
}

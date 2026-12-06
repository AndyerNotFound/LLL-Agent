use super::*;
use lll_agent_loop::subagent::{ApprovalDecision, ControlAction, MessageDelivery};

fn command(args: &[&str]) -> Result<Command, &'static str> {
    parse(args.iter().map(|arg| OsString::from(*arg)))
}

#[test]
fn one_shot_source_contract_stays_compatible_with_cli_integration_tests() {
    let Command::Run(args) =
        command(&["--config", "agent.json", "--buffered-request", "hello"]).unwrap()
    else {
        panic!("one-shot command expected");
    };
    assert_eq!(args.source.config, Some(PathBuf::from("agent.json")));
    assert!(args.source.buffered_request);
    assert_eq!(args.prompt.as_deref(), Some("hello"));
    assert!(matches!(
        command(&["--providers", "providers.yaml", "hello"]),
        Ok(Command::Run(_))
    ));
    assert!(matches!(command(&["--help"]), Ok(Command::Help)));
    assert!(matches!(
        command(&["--print-default-config"]),
        Ok(Command::PrintDefaultConfig)
    ));
    let Command::Run(args) = command(&["--config", "a", "--", "--literal"]).unwrap() else {
        panic!("run expected");
    };
    assert_eq!(args.prompt.as_deref(), Some("--literal"));
}

#[test]
fn daemon_is_explicit_and_requires_one_endpoint_source() {
    let Command::Daemon(args) = command(&[
        "daemon",
        "--providers",
        "routes.yaml",
        "--socket",
        "/private/sock",
    ])
    .unwrap() else {
        panic!("daemon expected");
    };
    assert_eq!(args.source.providers, Some(PathBuf::from("routes.yaml")));
    assert_eq!(args.socket, Some(PathBuf::from("/private/sock")));
    for args in [
        vec!["daemon"],
        vec!["daemon", "--config", "a", "prompt"],
        vec!["daemon", "--config", "a", "--providers", "b"],
        vec!["--providers", "a", "--buffered-request"],
        vec!["daemon", "--config", "a", "--socket", "s", "--socket", "t"],
        vec!["--help", "extra"],
        vec!["--config", "a", "--socket", "s"],
        vec!["--config", "a", "--config", "b"],
    ] {
        assert!(command(&args).is_err(), "unexpected acceptance: {args:?}");
    }
    for verb in ["status", "shutdown"] {
        let Command::Client(args) = command(&["daemon", verb, "--socket", "s"]).unwrap() else {
            panic!("client expected");
        };
        assert_eq!(args.socket, Some(PathBuf::from("s")));
        assert!(matches!(
            args.operation,
            ClientOperation::Status | ClientOperation::Shutdown
        ));
    }
}

#[test]
fn dispatch_defaults_and_all_permission_inputs_are_preserved_not_impersonated() {
    let Command::Client(args) = command(&["subagent", "dispatch"]).unwrap() else {
        panic!("dispatch expected");
    };
    let ClientOperation::Dispatch { request, task } = args.operation else {
        panic!("dispatch expected");
    };
    assert!(request.background);
    assert!(request.approver.is_none()); // runtime default is parent
    assert!(task.is_none()); // client, not parser, reads piped stdin
    let Command::Client(args) = command(&[
        "subagent",
        "dispatch",
        "--socket",
        "s",
        "--foreground",
        "--name",
        "worker",
        "--model",
        "registered",
        "--approver",
        "ancestor",
        "main",
        "--allowed-tools",
        "calc,echo",
        "--task",
        "work",
    ])
    .unwrap() else {
        panic!("dispatch expected");
    };
    let ClientOperation::Dispatch { request, task } = args.operation else {
        panic!("dispatch expected");
    };
    assert!(!request.background);
    assert_eq!(request.name.as_deref(), Some("worker"));
    assert_eq!(request.model.as_deref(), Some("registered"));
    assert_eq!(request.approver.as_deref(), Some("main"));
    assert_eq!(
        request.allowed_tools,
        Some(vec!["calc".into(), "echo".into()])
    );
    assert_eq!(task.as_deref(), Some("work"));
    let Command::Client(args) = command(&[
        "subagent",
        "dispatch",
        "--allowed-tools",
        "",
        "--",
        "--task-data",
    ])
    .unwrap() else {
        panic!("dispatch expected");
    };
    let ClientOperation::Dispatch { request, task } = args.operation else {
        panic!("dispatch expected");
    };
    assert_eq!(request.allowed_tools, Some(vec![]));
    assert_eq!(task.as_deref(), Some("--task-data"));
}

#[test]
fn controls_have_strict_action_specific_fields() {
    let Command::Client(args) = command(&[
        "subagent",
        "control",
        "--uid",
        "child",
        "--action",
        "send_message",
        "--message",
        "next",
        "--delivery",
        "interrupt",
        "--reason",
        "follow up",
    ])
    .unwrap() else {
        panic!("control expected");
    };
    let ClientOperation::Control(request) = args.operation else {
        panic!("control expected");
    };
    assert_eq!(request.action, ControlAction::SendMessage);
    assert_eq!(request.delivery, MessageDelivery::Interrupt);
    let Command::Client(args) = command(&[
        "subagent",
        "control",
        "--action",
        "approval",
        "--approval-id",
        "approval-1",
        "--decision",
        "approve",
    ])
    .unwrap() else {
        panic!("control expected");
    };
    let ClientOperation::Control(request) = args.operation else {
        panic!("control expected");
    };
    assert_eq!(request.decision, Some(ApprovalDecision::Approve));
    assert!(request.uid.is_none()); // runtime batch still enforces assigned User
    let Command::Client(args) = command(&["subagent", "query", "--uid", "child"]).unwrap() else {
        panic!("query expected");
    };
    assert!(matches!(args.operation, ClientOperation::Query { uid: Some(uid) } if uid == "child"));
}

#[test]
fn rejects_actor_overrides_duplicates_and_inapplicable_fields() {
    for args in [
        vec!["subagent", "dispatch", "--parent", "other", "work"],
        vec![
            "subagent", "control", "--actor", "main", "--action", "cancel",
        ],
        vec!["subagent", "query", "--session", "other"],
        vec!["subagent", "dispatch", "--background", "yes", "work"],
        vec![
            "subagent",
            "dispatch",
            "--foreground",
            "--background",
            "true",
            "work",
        ],
        vec!["subagent", "dispatch", "--task", "one", "two"],
        vec![
            "subagent",
            "dispatch",
            "--allowed-tools",
            "echo,echo",
            "work",
        ],
        vec![
            "subagent",
            "dispatch",
            "--allowed-tools",
            "echo,,calc",
            "work",
        ],
        vec!["subagent", "dispatch", "--approver", "unverified", "work"],
        vec!["subagent", "query", "--task", "work"],
        vec!["subagent", "control", "--action", "reroll"],
        vec!["subagent", "control", "--action", "send_message"],
        vec![
            "subagent",
            "control",
            "--action",
            "approval",
            "--decision",
            "approve",
        ],
        vec![
            "subagent",
            "control",
            "--action",
            "cancel",
            "--message",
            "x",
        ],
        vec![
            "subagent",
            "control",
            "--action",
            "cancel",
            "--delivery",
            "inbox",
        ],
        vec![
            "subagent",
            "control",
            "--action",
            "cancel",
            "--decision",
            "deny",
        ],
        vec!["subagent", "query", "--uid", "one", "--uid", "two"],
        vec!["daemon", "status", "--config", "a"],
    ] {
        assert!(command(&args).is_err(), "unexpected acceptance: {args:?}");
    }
}

#[cfg(unix)]
#[test]
fn paths_may_be_non_utf8_but_text_must_be_utf8() {
    use std::os::unix::ffi::OsStringExt;
    let path = OsString::from_vec(vec![b'/', b'x', 0xff]);
    let Command::Daemon(args) =
        parse(vec!["daemon".into(), "--config".into(), path.clone()]).unwrap()
    else {
        panic!("daemon expected");
    };
    assert_eq!(args.source.config, Some(PathBuf::from(path.clone())));
    assert!(parse(vec!["subagent".into(), "dispatch".into(), path]).is_err());
}

#[test]
fn help_after_endpoint_options_keeps_the_legacy_parse_contract() {
    assert!(matches!(
        command(&["--config", "missing.json", "--help"]),
        Ok(Command::Help)
    ));
    assert!(matches!(
        command(&["--providers", "missing.yaml", "-h"]),
        Ok(Command::Help)
    ));
    let parsed = command(&["--config", "missing.json", "--", "--help"]).unwrap();
    let Command::Run(args) = parsed else {
        panic!("literal prompt expected");
    };
    assert_eq!(args.prompt.as_deref(), Some("--help"));
}

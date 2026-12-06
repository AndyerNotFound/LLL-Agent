use super::*;
use lll_agent_loop::subagent::{ApprovalDecision, ControlAction, MessageDelivery};
use lll_agent_loop::task_list::TaskStatus;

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
    assert!(args.source.mcp_config.is_none());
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
fn mcp_config_is_an_independent_optional_input() {
    // The pre-existing invocation keeps an absent MCP document.
    let Command::Run(args) = command(&["--config", "a", "hi"]).unwrap() else {
        panic!("run expected");
    };
    assert!(args.source.mcp_config.is_none());

    // It selects servers, not the endpoint, and option order does not matter.
    for args in [
        vec!["--config", "a", "--mcp-config", "m", "hi"],
        vec!["--mcp-config", "m", "--config", "a", "hi"],
    ] {
        let Command::Run(parsed) = command(&args).unwrap() else {
            panic!("run expected");
        };
        assert_eq!(parsed.source.config, Some(PathBuf::from("a")));
        assert_eq!(parsed.source.mcp_config, Some(PathBuf::from("m")));
        assert_eq!(parsed.prompt.as_deref(), Some("hi"));
    }
    let parsed = command(&["--providers", "p", "--mcp-config", "m"]).unwrap();
    let Command::Run(args) = parsed else {
        panic!("run expected");
    };
    assert_eq!(args.source.providers, Some(PathBuf::from("p")));
    assert_eq!(args.source.mcp_config, Some(PathBuf::from("m")));
    assert!(args.prompt.is_none()); // the prompt still comes from stdin

    // The daemon shares the source and adds no MCP-specific option of its own.
    let parsed = command(&["daemon", "--config", "a", "--mcp-config", "m"]).unwrap();
    let Command::Daemon(args) = parsed else {
        panic!("daemon expected");
    };
    assert_eq!(args.source.mcp_config, Some(PathBuf::from("m")));
    assert!(args.socket.is_none());

    // MCP alone is not an endpoint, and the option is a single-valued path.
    for args in [
        vec!["--mcp-config", "m", "hi"],
        vec!["--config", "a", "--mcp-config"],
        vec!["--config", "a", "--mcp-config", "--providers", "b"],
        vec!["daemon", "--config", "a", "--mcp-config", "b", "hi"],
        vec!["daemon", "status", "--mcp-config", "b"],
    ] {
        assert!(command(&args).is_err(), "unexpected acceptance: {args:?}");
    }
    let mut duplicate = vec!["--config", "a", "--mcp-config", "x"];
    duplicate.extend(["--mcp-config", "y"]);
    assert!(command(&duplicate).is_err());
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
    let mcp_argv = vec![
        "--config".into(),
        "agent.json".into(),
        "--mcp-config".into(),
        path.clone(),
    ];
    let Command::Run(args) = parse(mcp_argv).unwrap() else {
        panic!("run expected");
    };
    assert_eq!(args.source.mcp_config, Some(PathBuf::from(path.clone())));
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

#[test]
fn root_runs_accept_state_dir_and_conversation() {
    let Command::Run(args) = command(&[
        "--config",
        "agent.json",
        "--state-dir",
        "/tmp/tasks",
        "--conversation",
        "chat-1",
        "hello",
    ])
    .unwrap() else {
        panic!("run expected");
    };
    assert_eq!(args.source.state_dir, Some(PathBuf::from("/tmp/tasks")));
    assert_eq!(args.source.conversation.as_deref(), Some("chat-1"));
    assert_eq!(args.prompt.as_deref(), Some("hello"));

    for duplicate in [
        vec!["--config", "a", "--state-dir", "x", "--state-dir", "y"],
        vec![
            "--config",
            "a",
            "--conversation",
            "x",
            "--conversation",
            "y",
        ],
    ] {
        assert!(command(&duplicate).is_err());
    }
    assert!(command(&["--config", "a", "--conversation", " "]).is_err());
}

#[test]
fn task_commands_parse_the_four_states_and_reminder_switch() {
    let Command::Task(args) =
        command(&["task", "list", "--conversation", "chat-1", "--json"]).unwrap()
    else {
        panic!("task list expected");
    };
    assert!(matches!(args.action, TaskCliAction::List));
    assert_eq!(args.conversation.as_deref(), Some("chat-1"));
    assert!(args.json);

    let Command::Task(args) = command(&[
        "task",
        "add",
        "--content",
        "write the report",
        "--id",
        "report",
        "--status",
        "in_progress",
    ])
    .unwrap() else {
        panic!("task add expected");
    };
    let TaskCliAction::Add {
        id,
        content,
        status,
    } = args.action
    else {
        panic!("add action expected");
    };
    assert_eq!(id.as_deref(), Some("report"));
    assert_eq!(content, "write the report");
    assert_eq!(status, TaskStatus::InProgress);

    let Command::Task(args) = command(&["task", "status", "report", "completed"]).unwrap() else {
        panic!("task status expected");
    };
    assert!(matches!(
        args.action,
        TaskCliAction::SetStatus {
            status: TaskStatus::Completed,
            ..
        }
    ));
    assert!(command(&["task", "status", "report", "done"]).is_err());

    let Command::Task(args) = command(&["task", "remove", "report"]).unwrap() else {
        panic!("task remove expected");
    };
    assert!(matches!(args.action, TaskCliAction::Remove { .. }));

    for (value, expected) in [("off", 0), ("0", 0), ("4", 4)] {
        let Command::Task(args) = command(&["task", "remind", value]).unwrap() else {
            panic!("task remind expected");
        };
        assert!(matches!(
            args.action,
            TaskCliAction::SetReminder { every } if every == expected
        ));
    }
    assert!(command(&["task", "remind", "1001"]).is_err());
    assert!(command(&["task", "unknown"]).is_err());
}

#[test]
fn conversation_reroll_is_a_standalone_command() {
    let Command::Conversation(args) = command(&[
        "conversation",
        "reroll",
        "--conversation",
        "chat-1",
        "--json",
    ])
    .unwrap() else {
        panic!("conversation reroll expected");
    };
    assert_eq!(args.conversation.as_deref(), Some("chat-1"));
    assert!(args.json);
    assert!(command(&["conversation", "reroll", "extra"]).is_err());
    assert!(command(&["conversation", "reset"]).is_err());
}

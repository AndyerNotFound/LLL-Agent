//! Protocol v2 host supervision, tested over independent pipes.

mod support {
    include!("support/bridge_host.rs");
}
use lll_agent_loop::host_bridge::SessionEnd;
use serde_json::json;
use support::*;

#[test]
fn disabled_subagents_are_absent_and_host_dispatch_is_refused() {
    let host = Host::start();
    host.open(json!({"limits":{"enable_subagents":false}}));
    let ready = host.expect("ready");
    assert!(!ready["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|name| name == "dispatch_sub_agent"));
    host.send(json!({"type":"dispatch","request_id":"d1","request":{"task":"work"}}));
    let reply = host.expect("sub_agent_reply");
    assert!(reply["error"].as_str().unwrap().contains("disabled"));
    assert_eq!(host.shutdown(), SessionEnd::Shutdown);
}

#[test]
fn host_dispatch_injects_target_presets_and_emits_a_terminal_archive() {
    let host = Host::start();
    host.open(json!({"limits":{"host_subagents_only":true,"subagent_tool_approval":false}}));
    host.expect("ready");
    host.send(json!({"type":"dispatch","request_id":"d1",
        "request":{"task":"specific task","name":"reviewer","allowed_tools":[]},
        "preset":{"system_prompt":"Target persona", "model":"target-route",
            "messages":[{"role":"user","content":"preset question"},{"role":"assistant","content":"preset answer"}]}}));
    let mut requested = false;
    let mut replied = false;
    let mut completed = false;
    for _ in 0..12 {
        let frame = host.next();
        match frame["type"].as_str().unwrap() {
            "sub_agent_reply" => {
                assert!(frame["error"].is_null(), "{frame}");
                replied = true;
            }
            "model_request" => {
                assert_eq!(frame["model"], "target-route");
                assert!(frame["messages"][0]["content"]
                    .as_str()
                    .unwrap()
                    .contains("Target persona"));
                assert!(frame["messages"][0]["content"]
                    .as_str()
                    .unwrap()
                    .contains("delegated sub-agent"));
                assert!(frame["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|m| m["content"] == "preset answer"));
                assert!(frame["tools"].as_array().unwrap().is_empty());
                host.answer_model(&frame, "reviewed");
                requested = true;
            }
            "sub_agent_event" if frame["agent"]["status"] == "Completed" => {
                assert_eq!(frame["agent"]["output"], "reviewed");
                assert!(frame["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|m| m["content"] == "reviewed"));
                completed = true;
            }
            "sub_agent_event" => {}
            _ => panic!("unexpected frame: {frame}"),
        }
        if requested && replied && completed {
            break;
        }
    }
    assert!(requested && replied && completed);
    assert_eq!(host.shutdown(), SessionEnd::Shutdown);
}

#[test]
fn multiple_root_runs_keep_the_committed_history() {
    let host = Host::start();
    host.open(json!({"limits":{"enable_subagents":false}}));
    host.expect("ready");
    host.send(json!({"type":"run","input":"first"}));
    let first = host.expect("model_request");
    host.answer_model(&first, "answer one");
    host.expect("turn_end");
    host.send(json!({"type":"run","input":"second"}));
    let second = host.expect("model_request");
    assert!(second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["content"] == "answer one"));
    host.answer_model(&second, "answer two");
    host.expect("turn_end");
    assert_eq!(host.shutdown(), SessionEnd::Shutdown);
}

#[test]
fn a_target_cannot_add_tools_to_the_parent_capability_snapshot() {
    let host = Host::start();
    host.open(json!({"limits":{"host_subagents_only":true}}));
    host.expect("ready");
    host.send(json!({"type":"dispatch","request_id":"d1","request":{"task":"work","allowed_tools":["unknown"]}}));
    let reply = host.expect("sub_agent_reply");
    assert!(reply["error"].as_str().unwrap().contains("subset"));
    assert_eq!(host.shutdown(), SessionEnd::Shutdown);
}

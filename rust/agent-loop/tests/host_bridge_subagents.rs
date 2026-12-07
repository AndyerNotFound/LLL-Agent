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

#[test]
fn a_late_grandchild_result_wakes_its_idle_parent() {
    let host = Host::start();
    host.open(json!({"limits":{"host_subagents_only":true,"subagent_tool_approval":false}}));
    host.expect("ready");
    host.send(json!({"type":"dispatch","request_id":"parent","request":{"task":"parent task","allowed_tools":[]},
        "preset":{"model":"parent-route"}}));
    let mut parent_uid = None;
    let mut parent_request = None;
    while parent_uid.is_none() || parent_request.is_none() {
        let frame = host.next();
        match frame["type"].as_str().unwrap() {
            "sub_agent_reply" => parent_uid = frame["agents"][0]["uid"].as_str().map(String::from),
            "model_request" => parent_request = Some(frame),
            "sub_agent_event" => {}
            _ => panic!("unexpected frame: {frame}"),
        }
    }
    let parent_uid = parent_uid.unwrap();
    host.send(json!({"type":"dispatch","request_id":"grandchild","parent_uid":parent_uid,
        "request":{"task":"grandchild task","allowed_tools":[]},"preset":{"model":"grandchild-route"}}));
    let mut grandchild_request = None;
    let mut grandchild_reply = false;
    while grandchild_request.is_none() || !grandchild_reply {
        let frame = host.next();
        match frame["type"].as_str().unwrap() {
            "sub_agent_reply" => grandchild_reply = true,
            "model_request" => grandchild_request = Some(frame),
            "sub_agent_event" => {}
            _ => panic!("unexpected frame: {frame}"),
        }
    }
    host.answer_model(&parent_request.unwrap(), "waiting for research");
    loop {
        let frame = host.expect("sub_agent_event");
        if frame["agent"]["uid"] == parent_uid && frame["agent"]["status"] == "Completed" {
            break;
        }
    }
    host.answer_model(&grandchild_request.unwrap(), "research result");
    loop {
        let frame = host.next();
        match frame["type"].as_str().unwrap() {
            "model_request" => {
                assert_eq!(frame["model"], "parent-route");
                assert!(frame["messages"].to_string().contains("research result"));
                host.answer_model(&frame, "final report");
                break;
            }
            "sub_agent_event" => {}
            _ => panic!("unexpected frame: {frame}"),
        }
    }
    assert_eq!(host.shutdown(), SessionEnd::Shutdown);
}

#[test]
fn canceling_a_completed_parent_still_cancels_running_descendants() {
    let host = Host::start();
    host.open(json!({"limits":{"host_subagents_only":true,"subagent_tool_approval":false}}));
    host.expect("ready");
    host.send(json!({"type":"dispatch","request_id":"parent","request":{"task":"parent task","allowed_tools":[]},
        "preset":{"model":"parent-route"}}));
    let mut parent_uid = None;
    let mut parent_request = None;
    while parent_uid.is_none() || parent_request.is_none() {
        let frame = host.next();
        match frame["type"].as_str().unwrap() {
            "sub_agent_reply" => parent_uid = frame["agents"][0]["uid"].as_str().map(String::from),
            "model_request" => parent_request = Some(frame),
            "sub_agent_event" => {}
            _ => panic!("unexpected frame: {frame}"),
        }
    }
    let parent_uid = parent_uid.unwrap();
    host.send(json!({"type":"dispatch","request_id":"grandchild","parent_uid":parent_uid,
        "request":{"task":"grandchild task","allowed_tools":[]},"preset":{"model":"grandchild-route"}}));
    while host.next()["type"] != "model_request" {}
    host.answer_model(&parent_request.unwrap(), "parent finished");
    loop {
        let frame = host.next();
        if frame["type"] == "sub_agent_event"
            && frame["agent"]["uid"] == parent_uid
            && frame["agent"]["status"] == "Completed"
        {
            break;
        }
    }
    host.send(json!({"type":"control","request_id":"cancel","request":{"uid":parent_uid,"action":"cancel"}}));
    loop {
        let frame = host.next();
        if frame["type"] == "sub_agent_event"
            && frame["agent"]["model"] == "grandchild-route"
            && frame["agent"]["status"] == "Canceled"
        {
            break;
        }
    }
    assert_eq!(host.shutdown(), SessionEnd::Shutdown);
}

//! Bridge-specific sub-agent reroll ordering and identity regression coverage.

mod support {
    include!("support/bridge_host.rs");
}

use lll_agent_loop::host_bridge::SessionEnd;
use serde_json::json;
use support::*;

#[test]
fn failed_child_reroll_returns_its_new_uid_before_a_continuation_can_run() {
    let host = Host::start();
    host.open(json!({
        "limits": {
            "host_subagents_only": true,
            "subagent_tool_approval": false
        }
    }));
    host.expect("ready");
    host.send(json!({
        "type": "dispatch",
        "request_id": "dispatch",
        "request": {"task": "retryable task", "allowed_tools": []},
        "preset": {"model": "retry-route"}
    }));

    let mut source_uid = None;
    let mut first_model_request = None;
    while source_uid.is_none() || first_model_request.is_none() {
        let frame = host.next();
        match frame["type"].as_str().unwrap() {
            "sub_agent_reply" => {
                assert!(frame["error"].is_null(), "{frame}");
                source_uid = frame["agents"][0]["uid"].as_str().map(str::to_owned);
            }
            "model_request" => first_model_request = Some(frame),
            "sub_agent_event" => {}
            _ => panic!("unexpected frame: {frame}"),
        }
    }
    let source_uid = source_uid.unwrap();
    let first_model_request = first_model_request.unwrap();
    host.send(json!({
        "type": "model_reply",
        "id": first_model_request["id"],
        "error": {"kind": "fatal", "detail": "fixture failure"}
    }));

    loop {
        let frame = host.next();
        if frame["type"] == "sub_agent_event"
            && frame["agent"]["uid"] == source_uid
            && frame["agent"]["status"] == "Failure"
        {
            break;
        }
    }

    host.send(json!({
        "type": "control",
        "request_id": "reroll",
        "request": {
            "uid": source_uid,
            "action": "reroll"
        }
    }));
    let rerolled = loop {
        let frame = host.next();
        match frame["type"].as_str().unwrap() {
            "sub_agent_reply" if frame["request_id"] == "reroll" => {
                assert!(frame["error"].is_null(), "{frame}");
                break frame["agents"][0].clone();
            }
            "model_request" => panic!("a deferred reroll must wait for its persisted identity"),
            "sub_agent_event" => {}
            _ => panic!("unexpected frame: {frame}"),
        }
    };
    let new_uid = rerolled["uid"].as_str().unwrap();
    assert_ne!(new_uid, source_uid);
    assert_eq!(rerolled["reroll_of"], source_uid);
    assert_eq!(rerolled["status"], "In pending");
    assert!(rerolled["task_uid"].is_null());

    host.send(json!({
        "type": "control",
        "request_id": "continue",
        "request": {
            "uid": new_uid,
            "action": "send_message",
            "message": "continue after failure"
        }
    }));

    let mut continued_request = None;
    let mut continue_reply = false;
    while continued_request.is_none() || !continue_reply {
        let frame = host.next();
        match frame["type"].as_str().unwrap() {
            "sub_agent_reply" if frame["request_id"] == "continue" => {
                assert!(frame["error"].is_null(), "{frame}");
                assert_eq!(frame["agents"][0]["uid"], new_uid);
                continue_reply = true;
            }
            "model_request" => {
                assert_eq!(frame["model"], "retry-route");
                assert!(frame["messages"]
                    .to_string()
                    .contains("continue after failure"));
                continued_request = Some(frame);
            }
            "sub_agent_event" => {}
            _ => panic!("unexpected frame: {frame}"),
        }
    }
    host.answer_model(&continued_request.unwrap(), "continued successfully");
    loop {
        let frame = host.next();
        if frame["type"] == "sub_agent_event"
            && frame["agent"]["uid"] == new_uid
            && frame["agent"]["status"] == "Completed"
        {
            assert_eq!(frame["agent"]["output"], "continued successfully");
            break;
        }
    }
    assert_eq!(host.shutdown(), SessionEnd::Shutdown);
}

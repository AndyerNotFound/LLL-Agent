//! A root turn is driven end-to-end through the host bridge.

mod support {
    include!("support/bridge_host.rs");
}

use lll_agent_loop::host_bridge::SessionEnd;
use serde_json::json;
use support::*;

#[test]
fn a_zero_tool_root_turn_returns_its_output_and_transcript() {
    let host = Host::start();
    host.open(json!({
        "tools": [],
        "limits": {
            "enable_subagents": false,
            "host_subagents_only": true
        }
    }));

    let ready = host.expect("ready");
    assert!(ready["tools"].as_array().unwrap().is_empty(), "{ready}");

    host.send(json!({"type": "run", "input": "hello from the host"}));
    let request = host.expect("model_request");
    assert_eq!(request["messages"][0]["role"], "user");
    assert_eq!(request["messages"][0]["content"], "hello from the host");
    assert!(request["tools"].as_array().unwrap().is_empty());
    host.answer_model(&request, "root loop works");

    let end = host.expect("turn_end");
    assert_eq!(end["status"], "completed", "{end}");
    assert_eq!(end["output"], "root loop works");
    assert_eq!(end["retries"], 0);
    assert!(end["compactions"].as_array().unwrap().is_empty());
    assert_eq!(end["usage"]["completion_tokens"], 2);

    assert_eq!(host.shutdown(), SessionEnd::Shutdown);
}

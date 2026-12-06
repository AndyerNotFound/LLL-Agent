//! End-to-end MCP discovery and tool routing without npm, uvx or external services.
//! The fixture is a local unbuffered Python process using the stdio protocol.
use lll_agent_loop::mcp::McpConfig;
use lll_agent_loop::model::{FunctionCall, Message, ModelClient, ModelFailure, Reply, ToolCall};
use lll_agent_loop::task::TaskState;
use lll_agent_loop::tool::{CancellationToken, Tool, ToolContext, ToolResult, ToolSchema};
use lll_agent_loop::tool_loop::ToolLoop;
use lll_agent_loop::{AgentConfig, GenericAgent, ToolRegistry};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

const SERVER: &str = r#"
import sys, json, time, os
tool_calls = 0
for line in sys.stdin:
    req = json.loads(line)
    method = req.get('method')
    if 'id' not in req:
        continue
    if method == 'initialize':
        result = {'protocolVersion':'2025-11-25','capabilities':{'tools':{}},'serverInfo':{'name':'fixture','version':'1'}}
    elif method == 'tools/list':
        cursor = req.get('params', {}).get('cursor')
        names = ['echo', 'fail', 'slow'] if cursor is not None else ['first']
        result = {'tools':[{'name':name,'description':'fixture tool','inputSchema':{'type':'object','properties':{'text':{'type':'string'},'headers':{'type':'object'},'mode':{'type':'string'}}}} for name in names]}
        if cursor is None:
            result['nextCursor'] = ''
    elif method == 'tools/call':
        tool_calls += 1
        params = req['params']
        if params['name'] == 'slow':
            time.sleep(params.get('arguments', {}).get('delay', 0.3))
        result = {'content':[{'type':'text','text':'fixture output'}], 'structuredContent':{'arguments':params.get('arguments', {}),'configuredEnv':os.environ.get('MCP_FIXTURE_VALUE'),'toolCalls':tool_calls}, 'isError':params['name'] == 'fail'}
    else:
        print(json.dumps({'jsonrpc':'2.0','id':req['id'],'error':{'code':-32601,'message':'not found'}}), flush=True)
        continue
    print(json.dumps({'jsonrpc':'2.0','id':req['id'],'result':result}), flush=True)
"#;

struct UnusedModel;
impl ModelClient for UnusedModel {
    fn complete(&self, _: &[Message], _: &[Value], _: &AgentConfig) -> Result<Reply, ModelFailure> {
        panic!("tool tests must not contact a model")
    }
}

fn mcp(execution: &str, approval: bool, timeout: u64) -> McpConfig {
    serde_json::from_value(json!({"servers":{"fixture":{
        "transport":{"type":"stdio","command":"python3","args":["-u","-c",SERVER],"env":{"MCP_FIXTURE_VALUE":"configured"}},
        "default_policy":{"execution":execution,"requires_approval":approval},
        "request_timeout_millis":timeout
    }}})).unwrap()
}

fn agent(config: McpConfig) -> GenericAgent {
    GenericAgent::builder(AgentConfig::default())
        .model(Arc::new(UnusedModel))
        .mcp(config)
        .build()
        .unwrap()
}

fn context(agent: &GenericAgent) -> ToolContext {
    let runtime = agent.runtime();
    ToolContext {
        session_id: "test".into(),
        agent_id: "main".into(),
        depth: 0,
        foreground: true,
        config: runtime.config().clone(),
        tasks: runtime.tasks().clone(),
        inbox: runtime.inbox().clone(),
        runtime: runtime.clone(),
        cancellation: CancellationToken::default(),
    }
}

fn call(name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: "call-1".into(),
        kind: "function".into(),
        function: FunctionCall {
            name: format!("mcp__fixture__{name}"),
            arguments: arguments.to_string(),
        },
    }
}

#[test]
fn stdio_discovers_all_pages_and_models_only_supply_argument_bodies() {
    let agent = agent(mcp("foreground", false, 2_000));
    assert!(agent
        .runtime()
        .tools()
        .names()
        .contains(&"mcp__fixture__echo".into()));
    assert!(agent
        .runtime()
        .tools()
        .names()
        .contains(&"mcp__fixture__first".into()));
    let args = json!({"text":"hello","headers":{"Authorization":"model-value"},"mode":"background_linear","url":"https://model.invalid/"});
    let result = ToolLoop::execute_one(&context(&agent), &call("echo", args.clone()));
    assert!(!result.error, "{}", result.content);
    assert!(result.task_uid.is_none());
    assert!(agent.runtime().tasks().is_empty());
    let body: Value = serde_json::from_str(&result.content).unwrap();
    assert_eq!(body["structuredContent"]["arguments"], args);
    assert_eq!(body["structuredContent"]["configuredEnv"], "configured");
    let schema = agent
        .runtime()
        .tools()
        .get("mcp__fixture__echo")
        .unwrap()
        .schema();
    assert!(schema
        .parameters
        .get("properties")
        .unwrap()
        .get("text")
        .is_some());
    assert!(!schema.description.contains("configured"));
}

#[test]
fn host_module_policy_controls_background_routing_and_preserves_tool_failure() {
    for mode in ["background_poll", "background_linear"] {
        let agent = agent(mcp(mode, false, 2_000));
        let result = ToolLoop::execute_one(
            &context(&agent),
            &call("fail", json!({"mode":"foreground"})),
        );
        let uid = result
            .task_uid
            .expect("host module selects background execution");
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let record = agent.runtime().tasks().get(&uid).unwrap();
            if record.is_done() {
                assert_eq!(record.state, TaskState::Failed);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "MCP background tool did not terminate"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn foreground_tool_error_and_timeout_are_not_successful_results() {
    let agent = agent(mcp("foreground", false, 50));
    let error = ToolLoop::execute_one(&context(&agent), &call("fail", json!({})));
    assert!(error.error);
    assert!(error.content.contains("fixture output"));
    let timeout = ToolLoop::execute_one(&context(&agent), &call("slow", json!({})));
    assert!(timeout.error);
    assert!(timeout.content.contains("timed out"));
}

#[test]
fn local_allowlist_filters_the_catalog_before_registration() {
    let mut config = mcp("foreground", false, 2_000);
    config.servers.get_mut("fixture").unwrap().allowed_tools = Some(vec!["echo".into()]);
    let agent = agent(config);
    assert_eq!(agent.runtime().tools().names(), vec!["mcp__fixture__echo"]);
    let result = ToolLoop::execute_one(&context(&agent), &call("fail", json!({})));
    assert!(result.error);
}

struct ExistingTool;
impl Tool for ExistingTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "mcp__fixture__echo".into(),
            description: "native".into(),
            parameters: json!({"type":"object"}),
        }
    }
    fn execute(&self, _: &ToolContext, call: &ToolCall) -> Result<ToolResult, String> {
        Ok(ToolResult::ok(call, "native"))
    }
}

#[test]
fn catalog_collisions_leave_the_existing_registry_untouched() {
    let tools = ToolRegistry::new();
    tools.register(ExistingTool);
    let result = GenericAgent::builder(AgentConfig::default())
        .model(Arc::new(UnusedModel))
        .tools(tools.clone())
        .mcp(mcp("foreground", false, 2_000))
        .build();
    assert!(result.is_err());
    assert_eq!(tools.names(), vec!["mcp__fixture__echo"]);
    assert_eq!(
        tools
            .get("mcp__fixture__echo")
            .unwrap()
            .schema()
            .description,
        "native"
    );
}

struct DenyApproval;
impl lll_agent_loop::ApprovalHandler for DenyApproval {
    fn approve(&self, _: &lll_agent_loop::tool::ToolApproval) -> bool {
        false
    }
}

#[test]
fn denied_mcp_tools_never_reach_the_remote_server() {
    let mut config = mcp("foreground", true, 2_000);
    config.servers.get_mut("fixture").unwrap().tools.insert(
        "first".into(),
        lll_agent_loop::mcp::McpToolPolicy {
            requires_approval: false,
            ..Default::default()
        },
    );
    let agent = GenericAgent::builder(AgentConfig::default())
        .model(Arc::new(UnusedModel))
        .approval_handler(Arc::new(DenyApproval))
        .mcp(config)
        .build()
        .unwrap();
    let denied = ToolLoop::execute_one(&context(&agent), &call("echo", json!({})));
    assert!(denied.error);
    assert!(denied.content.contains("approval denied"));
    let first = ToolLoop::execute_one(&context(&agent), &call("first", json!({})));
    assert!(!first.error);
    let result: Value = serde_json::from_str(&first.content).unwrap();
    assert_eq!(result["structuredContent"]["toolCalls"], 1);
}

#[test]
fn dropping_the_host_cancels_detached_mcp_workers_with_retained_runtime_handles() {
    let agent = agent(mcp("background_linear", false, 60_000));
    let runtime = agent.runtime().clone();
    let result = ToolLoop::execute_one(&context(&agent), &call("slow", json!({"delay":5})));
    let uid = result.task_uid.unwrap();
    drop(agent);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if runtime.tasks().get(&uid).unwrap().is_done() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "detached MCP worker survived host shutdown"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

//! Real HTTP fixtures are local Python standard-library servers, never external MCP services.
use lll_agent_loop::mcp::McpConfig;
use lll_agent_loop::model::{FunctionCall, Message, ModelClient, ModelFailure, Reply, ToolCall};
use lll_agent_loop::tool::{CancellationToken, ToolContext};
use lll_agent_loop::tool_loop::ToolLoop;
use lll_agent_loop::{AgentConfig, GenericAgent};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

const SERVER: &str = r#"
import sys, json, queue
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
mode = sys.argv[1]
events = queue.Queue()
class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_GET(self):
        self.server.get_auth = self.headers.get('Authorization')
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.send_header('Connection', 'close')
        self.end_headers()
        endpoint = 'http://127.0.0.1:1/forbidden?session=fixture' if mode == 'cross_origin' else '/messages?session=fixture'
        try:
            self.wfile.write(('event: endpoint\ndata: '+endpoint+'\n\n').encode()); self.wfile.flush()
            while True:
                try: data = events.get(timeout=1)
                except queue.Empty: data = ': heartbeat\n\n'
                self.wfile.write(data.encode()); self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError): pass
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get('Content-Length', '0'))))
        if 'id' not in body:
            self.send_response(202); self.send_header('Content-Length','0'); self.end_headers(); return
        method = body['method']
        if method == 'initialize':
            self.server.version = body['params']['protocolVersion']
            result = {'protocolVersion':self.server.version,'capabilities':{'tools':{}},'serverInfo':{'name':'http-fixture','version':'1'}}
        elif method == 'tools/list':
            result = {'tools':[{'name':'echo','description':'fixture tool','inputSchema':{'type':'object','properties':{'headers':{'type':'object'},'mode':{'type':'string'},'fail_http':{'type':'boolean'}}}}]}
        elif method == 'tools/call':
            self.server.tool_calls += 1
            args = body['params'].get('arguments', {})
            if args.get('fail_http'):
                self.send_response(503); self.send_header('Content-Length','0'); self.end_headers(); return
            result = {'content':[{'type':'text','text':'ok'}], 'structuredContent':{'arguments':args,'authorization':self.headers.get('Authorization'),'getAuthorization':getattr(self.server,'get_auth',None),'custom':self.headers.get('X-User-Header'),'toolCalls':self.server.tool_calls,'protocol':self.server.version}}
        else:
            self.send_response(405); self.send_header('Content-Length','0'); self.end_headers(); return
        encoded = json.dumps({'jsonrpc':'2.0','id':body['id'],'result':result})
        if mode in ('legacy', 'cross_origin'):
            self.send_response(202); self.send_header('Content-Length','0'); self.end_headers()
            events.put('event: message\ndata: '+encoded+'\n\n')
        else:
            payload = ('data: '+encoded+'\n\n').encode() if mode == 'stream' else encoded.encode()
            self.send_response(200)
            self.send_header('Content-Type','text/event-stream' if mode == 'stream' else 'application/json')
            self.send_header('Content-Length',str(len(payload)))
            self.end_headers(); self.wfile.write(payload); self.wfile.flush()
server = ThreadingHTTPServer(('127.0.0.1',0),Handler)
server.daemon_threads = True
server.tool_calls = 0
print(server.server_port, flush=True)
server.serve_forever()
"#;

struct Fixture {
    child: Child,
    url: String,
}
impl Fixture {
    fn start(mode: &str) -> Self {
        let child = Command::new("python3")
            .args(["-u", "-c", SERVER, mode])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut fixture = Self {
            child,
            url: String::new(),
        };
        let mut port = String::new();
        BufReader::new(fixture.child.stdout.take().unwrap())
            .read_line(&mut port)
            .unwrap();
        let port: u16 = port
            .trim()
            .parse()
            .expect("fixture must report an ephemeral port");
        fixture.url = format!("http://127.0.0.1:{port}/mcp");
        fixture
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct UnusedModel;
impl ModelClient for UnusedModel {
    fn complete(&self, _: &[Message], _: &[Value], _: &AgentConfig) -> Result<Reply, ModelFailure> {
        panic!("MCP transport tests must not contact a model")
    }
}

fn agent(fixture: &Fixture, transport: &str) -> Result<GenericAgent, String> {
    let mcp: McpConfig = serde_json::from_value(json!({"servers":{"remote":{
        "transport":{"type":transport,"url":fixture.url,"headers":{"Authorization":"Bearer host-only","X-User-Header":"configured"}},
        "startup_timeout_millis":3000,"request_timeout_millis":3000,
        "default_policy":{"execution":"foreground","requires_approval":false}
    }}})).unwrap();
    let mut config = AgentConfig::default();
    config.network.strict_security = true;
    config.network.trusted_http_hosts.push("127.0.0.1".into());
    GenericAgent::builder(config)
        .model(Arc::new(UnusedModel))
        .mcp(mcp)
        .build()
}

fn invoke(agent: &GenericAgent, args: Value) -> lll_agent_loop::ToolResult {
    let runtime = agent.runtime();
    let context = ToolContext {
        session_id: "http-test".into(),
        agent_id: "main".into(),
        depth: 0,
        foreground: true,
        config: runtime.config().clone(),
        tasks: runtime.tasks().clone(),
        inbox: runtime.inbox().clone(),
        runtime: runtime.clone(),
        cancellation: CancellationToken::default(),
    };
    let call = ToolCall {
        id: "call".into(),
        kind: "function".into(),
        function: FunctionCall {
            name: "mcp__remote__echo".into(),
            arguments: args.to_string(),
        },
    };
    ToolLoop::execute_one(&context, &call)
}

#[test]
fn all_http_transports_keep_user_headers_out_of_model_control() {
    for (mode, transport) in [
        ("json", "streamable_http"),
        ("stream", "streamable_http"),
        ("legacy", "sse"),
    ] {
        let fixture = Fixture::start(mode);
        let agent = agent(&fixture, transport).unwrap();
        let args = json!({"headers":{"Authorization":"Bearer model"},"url":"http://model.invalid/","mode":"background_linear"});
        let result = invoke(&agent, args.clone());
        assert!(!result.error, "{}: {}", mode, result.content);
        assert!(result.task_uid.is_none());
        let body: Value = serde_json::from_str(&result.content).unwrap();
        let body = &body["structuredContent"];
        assert_eq!(body["arguments"], args);
        assert_eq!(body["authorization"], "Bearer host-only");
        assert_eq!(body["custom"], "configured");
        if mode == "legacy" {
            assert_eq!(body["getAuthorization"], "Bearer host-only");
            assert_eq!(body["protocol"], "2024-11-05");
        }
    }
}

#[test]
fn failed_http_tool_posts_are_not_replayed_by_network_or_sdk_recovery() {
    for (mode, transport) in [("json", "streamable_http"), ("legacy", "sse")] {
        let fixture = Fixture::start(mode);
        let agent = agent(&fixture, transport).unwrap();
        let failed = invoke(&agent, json!({"fail_http":true}));
        assert!(failed.error);
        assert!(!failed.content.contains("host-only"));
        let next = invoke(&agent, json!({}));
        assert!(!next.error, "{}", next.content);
        let body: Value = serde_json::from_str(&next.content).unwrap();
        assert_eq!(body["structuredContent"]["toolCalls"], 2);
    }
}

#[test]
fn legacy_sse_rejects_cross_origin_message_endpoints() {
    let fixture = Fixture::start("cross_origin");
    let error = agent(&fixture, "sse")
        .err()
        .expect("cross-origin endpoint must be rejected");
    assert!(!error.contains("host-only"));
    assert!(!error.contains("session=fixture"));
}

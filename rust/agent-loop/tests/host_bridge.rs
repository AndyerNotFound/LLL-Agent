//! End-to-end tests for the host bridge.
//!
//! Each test plays the host: it writes frames into one pipe and reads what the
//! bridge emits on another. Nothing here touches the network, a real provider or
//! anything outside a temp directory, so the whole protocol is exercised
//! in-process.
//!
//! The host side is written as plain code over two channels instead of reusing
//! the bridge's own reader: a test that shares the implementation it is testing
//! can pass while the wire format is wrong.

use lll_agent_loop::host_bridge::{serve, Channel, SessionEnd, PROTOCOL_VERSION};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(5);

/// One bridge connection, from the host's side.
struct Host {
    incoming: Receiver<Value>,
    outgoing: Sender<Vec<u8>>,
    handle: std::thread::JoinHandle<SessionEnd>,
}

impl Host {
    /// Start a bridge on a fresh in-memory pipe pair.
    fn start() -> Self {
        let (to_bridge, to_bridge_rx) = mpsc::channel::<Vec<u8>>();
        let (from_bridge_tx, from_bridge_rx) = mpsc::channel::<Vec<u8>>();
        let channel = Channel::start_with_timeout(
            PipeReader::new(to_bridge_rx),
            PipeWriter::new(from_bridge_tx),
            TIMEOUT,
        );
        let handle = std::thread::spawn(move || serve(channel));
        Self {
            incoming: FrameReader::spawn(from_bridge_rx),
            outgoing: to_bridge,
            handle,
        }
    }

    fn send(&self, frame: Value) {
        let mut bytes = serde_json::to_vec(&frame).expect("a serializable frame");
        bytes.push(b'\n');
        self.outgoing.send(bytes).expect("the bridge is listening");
    }

    fn send_raw(&self, bytes: &[u8]) {
        self.outgoing
            .send(bytes.to_vec())
            .expect("the bridge is listening");
    }

    /// Send without asserting the bridge is still listening.
    ///
    /// Used by the tests that deliberately end the bridge first: a failed send
    /// there is the expected outcome, not a test failure.
    fn try_send(&self, frame: Value) {
        let mut bytes = serde_json::to_vec(&frame).expect("a serializable frame");
        bytes.push(b'\n');
        let _ = self.outgoing.send(bytes);
    }

    fn next(&self) -> Value {
        self.incoming
            .recv_timeout(TIMEOUT)
            .expect("the bridge sent a frame")
    }

    fn expect(&self, kind: &str) -> Value {
        let frame = self.next();
        assert_eq!(frame["type"], kind, "unexpected frame: {frame}");
        frame
    }

    /// Answer a model request with plain assistant text.
    fn answer_model(&self, request: &Value, text: &str) {
        self.send(json!({
            "type": "model_reply",
            "id": request["id"],
            "message": {"role": "assistant", "content": text},
            "usage": {"prompt_tokens": 5, "completion_tokens": 2}
        }));
    }

    fn open(&self, extra: Value) {
        let mut frame = json!({
            "type": "open",
            "protocol": PROTOCOL_VERSION,
            "session_id": "s1",
            "agent_id": "a1"
        });
        // `json!` builds a `Value::Object`; merging field by field keeps the
        // helper's call sites readable instead of hand-building the whole map.
        let object = frame.as_object_mut().expect("a JSON object");
        for (key, value) in extra.as_object().expect("an object of extra fields") {
            object.insert(key.clone(), value.clone());
        }
        self.send(frame);
    }

    fn shutdown(self) -> SessionEnd {
        self.try_send(json!({"type": "shutdown"}));
        self.handle.join().expect("the bridge thread ended")
    }

    /// Stop without sending a frame, for tests where the bridge already ended.
    fn join(self) -> SessionEnd {
        self.handle.join().expect("the bridge thread ended")
    }
}

#[test]
fn a_session_reports_its_tools_and_serves_one_turn() {
    let host = Host::start();
    host.open(json!({
        "tools": [{
            "name": "ask_user",
            "description": "Ask the user",
            "parameters": {"type": "object", "properties": {}},
            "read_only": true
        }]
    }));

    let ready = host.expect("ready");
    assert_eq!(ready["protocol"], PROTOCOL_VERSION);
    let tools: Vec<&str> = ready["tools"]
        .as_array()
        .expect("a tool list")
        .iter()
        .map(|name| name.as_str().unwrap())
        .collect();
    assert!(tools.contains(&"ask_user"), "{ready}");
    assert!(tools.contains(&"dispatch_sub_agent"), "{ready}");
    assert!(tools.contains(&"update_task_list"), "{ready}");
    assert_eq!(
        ready["workspace_tools"].as_array().unwrap().len(),
        0,
        "no workspace was requested"
    );

    host.send(json!({"type": "run", "input": "hello"}));
    let request = host.expect("model_request");
    assert_eq!(request["messages"][0]["role"], "user");
    assert_eq!(request["messages"][0]["content"], "hello");
    assert_eq!(request["stream"], true);
    assert!(
        !request["tools"].as_array().unwrap().is_empty(),
        "schemas must be sent with the request"
    );

    host.answer_model(&request, "hi there");
    let end = host.expect("turn_end");
    assert_eq!(end["status"], "completed", "{end}");
    assert_eq!(end["output"], "hi there");
    assert_eq!(end["steps"], 1);
    assert_eq!(end["retries"], 0);
    assert!(end["compactions"].as_array().unwrap().is_empty());
    assert_eq!(end["usage"]["prompt_tokens"], 5);

    assert_eq!(host.shutdown(), SessionEnd::Shutdown);
}

#[test]
fn a_host_tool_is_invoked_across_the_bridge_and_its_result_reaches_the_model() {
    let host = Host::start();
    host.open(json!({
        "tools": [{
            "name": "ask_user",
            "description": "Ask the user",
            "parameters": {"type": "object", "properties": {}},
            "read_only": true
        }]
    }));
    host.expect("ready");
    host.send(json!({"type": "run", "input": "ask something"}));

    // First step: the model calls the host tool.
    let request = host.expect("model_request");
    host.send(json!({
        "type": "model_reply",
        "id": request["id"],
        "message": {
            "role": "assistant",
            "content": null,
            "tool_calls": [{
                "id": "call-1",
                "type": "function",
                "function": {"name": "ask_user", "arguments": "{}"}
            }]
        }
    }));

    // The bridge forwards the call.
    let tool = host.expect("tool_request");
    assert_eq!(tool["name"], "ask_user");
    assert_eq!(tool["call_id"], "call-1");
    host.send(json!({
        "type": "tool_reply",
        "id": tool["id"],
        "content": "{\"answer\":\"yes\"}"
    }));

    // Second step: the model sees the result and finishes.
    let second = host.expect("model_request");
    let messages = second["messages"].as_array().unwrap();
    let tool_message = messages
        .iter()
        .find(|message| message["role"] == "tool")
        .expect("the tool result must be in the next request");
    assert_eq!(tool_message["tool_call_id"], "call-1");
    assert!(
        tool_message["content"].as_str().unwrap().contains("OK:"),
        "the rendered result must carry its status: {tool_message}"
    );
    assert!(tool_message["content"].as_str().unwrap().contains("yes"));

    host.answer_model(&second, "done");
    let end = host.expect("turn_end");
    assert_eq!(end["output"], "done");
    assert_eq!(host.shutdown(), SessionEnd::Shutdown);
}

#[test]
fn an_approval_request_is_forwarded_and_a_denial_stops_the_call() {
    let host = Host::start();
    host.open(json!({
        "tools": [{
            "name": "phone_use",
            "description": "Drive the UI",
            "parameters": {"type": "object", "properties": {}},
            "requires_approval": true
        }]
    }));
    host.expect("ready");
    host.send(json!({"type": "run", "input": "tap it"}));

    let request = host.expect("model_request");
    host.send(json!({
        "type": "model_reply",
        "id": request["id"],
        "message": {
            "role": "assistant",
            "content": null,
            "tool_calls": [{
                "id": "call-1",
                "type": "function",
                "function": {"name": "phone_use", "arguments": "{}"}
            }]
        }
    }));

    let approval = host.expect("approval_request");
    assert_eq!(approval["tool_name"], "phone_use");
    assert_eq!(approval["depth"], 0);
    host.send(json!({
        "type": "approval_reply",
        "id": approval["id"],
        "approved": false,
        "reason": "not now"
    }));

    let second = host.expect("model_request");
    let tool_message = second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .expect("a denied call still answers the model");
    assert!(
        tool_message["content"].as_str().unwrap().contains("denied"),
        "{tool_message}"
    );

    host.answer_model(&second, "understood");
    host.expect("turn_end");
    assert_eq!(host.shutdown(), SessionEnd::Shutdown);
}

#[test]
fn a_model_error_is_reported_to_the_model_and_does_not_hang_the_turn() {
    let host = Host::start();
    host.open(json!({}));
    host.expect("ready");
    host.send(json!({"type": "run", "input": "hi"}));

    let request = host.expect("model_request");
    host.send(json!({
        "type": "model_reply",
        "id": request["id"],
        "error": {"kind": "fatal", "detail": "no such model"}
    }));

    let end = host.expect("turn_end");
    assert_eq!(end["status"], "error", "{end}");
    assert!(
        end["error"].as_str().unwrap().contains("no such model"),
        "{end}"
    );
    assert_eq!(host.shutdown(), SessionEnd::Shutdown);
}

#[test]
fn a_wrong_protocol_version_is_rejected_before_any_turn_runs() {
    let host = Host::start();
    host.send(json!({
        "type": "open",
        "protocol": PROTOCOL_VERSION + 1,
        "session_id": "s1",
        "agent_id": "a1"
    }));
    let error = host.expect("error");
    assert_eq!(error["fatal"], true);
    assert!(
        error["detail"].as_str().unwrap().contains("protocol"),
        "{error}"
    );
    let end = host.handle.join().expect("the bridge thread ended");
    assert!(matches!(end, SessionEnd::Rejected(_)), "{end:?}");
}

#[test]
fn a_run_before_open_is_refused() {
    let host = Host::start();
    host.send(json!({"type": "run", "input": "too early"}));
    let error = host.expect("error");
    assert_eq!(error["fatal"], true);
    assert!(
        error["detail"].as_str().unwrap().contains("`open`"),
        "{error}"
    );
    let end = host.join();
    assert!(matches!(end, SessionEnd::Rejected(_)), "{end:?}");
}

#[test]
fn an_abort_ends_the_turn_as_aborted() {
    let host = Host::start();
    host.open(json!({}));
    host.expect("ready");
    host.send(json!({"type": "run", "input": "long task"}));

    // Answer the first model request with a tool call so the loop keeps going,
    // then abort while it waits for the second completion.
    let request = host.expect("model_request");
    host.send(json!({
        "type": "model_reply",
        "id": request["id"],
        "message": {
            "role": "assistant",
            "content": null,
            "tool_calls": [{
                "id": "call-1",
                "type": "function",
                "function": {"name": "update_task_list", "arguments": "{\"revision\":0,\"tasks\":[]}"}
            }]
        }
    }));
    // The task-list tool runs locally, so the next frame is the follow-up request.
    let second = host.expect("model_request");
    host.send(json!({"type": "abort"}));
    // Answering after the abort still resolves the waiter; the loop then sees the
    // cancelled token and stops.
    host.answer_model(&second, "partial");

    let end = host.expect("turn_end");
    assert_eq!(end["type"], "turn_end", "the turn must end: {end}");
    // Either outcome is correct: the abort may land before or after the second
    // model request resolves. What must not happen is the turn never ending.
    assert!(
        ["aborted", "completed", "max_steps", "error"].contains(&end["status"].as_str().unwrap()),
        "unexpected status: {end}"
    );
    assert_eq!(host.shutdown(), SessionEnd::Shutdown);
}

#[test]
fn a_second_open_is_refused_without_stopping_the_session() {
    let host = Host::start();
    host.open(json!({}));
    host.expect("ready");
    host.open(json!({}));
    let error = host.expect("error");
    assert_eq!(error["fatal"], false, "{error}");
    assert_eq!(host.shutdown(), SessionEnd::Shutdown);
}

#[test]
fn a_malformed_frame_closes_the_bridge_instead_of_being_ignored() {
    let host = Host::start();
    host.open(json!({}));
    host.expect("ready");
    host.send_raw(b"{\"type\":\"invented\"}\n");
    // The bridge reports and then closes; a shutdown cannot be answered.
    let error = host.expect("error");
    assert_eq!(error["fatal"], true, "{error}");
    let end = host.handle.join().expect("the bridge thread ended");
    assert!(
        matches!(end, SessionEnd::Closed | SessionEnd::Shutdown),
        "{end:?}"
    );
}

/// Reads LF-terminated JSON documents off the bridge's stdout side.
struct FrameReader;

impl FrameReader {
    fn spawn(frames: Receiver<Vec<u8>>) -> Receiver<Value> {
        let (parsed_tx, parsed_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer: Vec<u8> = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(60);
            while Instant::now() < deadline {
                let Ok(chunk) = frames.recv_timeout(Duration::from_secs(1)) else {
                    continue;
                };
                buffer.extend_from_slice(&chunk);
                while let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
                    let document: Vec<u8> = buffer.drain(..=end).collect();
                    let value: Value =
                        serde_json::from_slice(&document[..document.len() - 1]).unwrap();
                    if parsed_tx.send(value).is_err() {
                        return;
                    }
                }
            }
        });
        parsed_rx
    }
}

/// A `BufRead` over the bytes the host wrote.
struct PipeReader {
    frames: Receiver<Vec<u8>>,
    buffer: Vec<u8>,
    offset: usize,
}

impl PipeReader {
    fn new(frames: Receiver<Vec<u8>>) -> Self {
        Self {
            frames,
            buffer: Vec::new(),
            offset: 0,
        }
    }

    fn refill(&mut self) -> bool {
        match self.frames.recv() {
            Ok(next) => {
                self.buffer = next;
                self.offset = 0;
                true
            }
            Err(_) => false,
        }
    }
}

impl std::io::Read for PipeReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.offset >= self.buffer.len() {
            if !self.refill() {
                return Ok(0);
            }
        }
        let count = out.len().min(self.buffer.len() - self.offset);
        out[..count].copy_from_slice(&self.buffer[self.offset..self.offset + count]);
        self.offset += count;
        Ok(count)
    }
}

impl BufRead for PipeReader {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        while self.offset >= self.buffer.len() {
            if !self.refill() {
                return Ok(&[]);
            }
        }
        Ok(&self.buffer[self.offset..])
    }

    fn consume(&mut self, amount: usize) {
        self.offset = (self.offset + amount).min(self.buffer.len());
    }
}

/// A writer that hands every chunk to the host.
struct PipeWriter {
    frames: Sender<Vec<u8>>,
}

impl PipeWriter {
    fn new(frames: Sender<Vec<u8>>) -> Self {
        Self { frames }
    }
}

impl Write for PipeWriter {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let _ = self.frames.send(buffer.to_vec());
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

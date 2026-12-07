use lll_agent_loop::host_bridge::{serve, Channel, SessionEnd, PROTOCOL_VERSION};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(5);

/// One bridge connection, from the host's side.
pub struct Host {
    incoming: Receiver<Value>,
    outgoing: Sender<Vec<u8>>,
    handle: std::thread::JoinHandle<SessionEnd>,
}

#[allow(dead_code)]
impl Host {
    /// Start a bridge on a fresh in-memory pipe pair.
    pub fn start() -> Self {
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

    pub fn send(&self, frame: Value) {
        let mut bytes = serde_json::to_vec(&frame).expect("a serializable frame");
        bytes.push(b'\n');
        self.outgoing.send(bytes).expect("the bridge is listening");
    }

    pub fn send_raw(&self, bytes: &[u8]) {
        self.outgoing
            .send(bytes.to_vec())
            .expect("the bridge is listening");
    }

    /// Send without asserting the bridge is still listening.
    ///
    /// Used by the tests that deliberately end the bridge first: a failed send
    /// there is the expected outcome, not a test failure.
    pub fn try_send(&self, frame: Value) {
        let mut bytes = serde_json::to_vec(&frame).expect("a serializable frame");
        bytes.push(b'\n');
        let _ = self.outgoing.send(bytes);
    }

    pub fn next(&self) -> Value {
        self.incoming
            .recv_timeout(TIMEOUT)
            .expect("the bridge sent a frame")
    }

    pub fn expect(&self, kind: &str) -> Value {
        let frame = self.next();
        assert_eq!(frame["type"], kind, "unexpected frame: {frame}");
        frame
    }

    /// Answer a model request with plain assistant text.
    pub fn answer_model(&self, request: &Value, text: &str) {
        self.send(json!({
            "type": "model_reply",
            "id": request["id"],
            "message": {"role": "assistant", "content": text},
            "usage": {"prompt_tokens": 5, "completion_tokens": 2}
        }));
    }

    pub fn open(&self, extra: Value) {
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

    pub fn shutdown(self) -> SessionEnd {
        self.try_send(json!({"type": "shutdown"}));
        self.handle.join().expect("the bridge thread ended")
    }

    /// Stop without sending a frame, for tests where the bridge already ended.
    pub fn join(self) -> SessionEnd {
        self.handle.join().expect("the bridge thread ended")
    }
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

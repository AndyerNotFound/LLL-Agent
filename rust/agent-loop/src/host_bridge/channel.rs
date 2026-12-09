//! Bidirectional frame channel with correlated request/response.
//!
//! The loop blocks: `ModelClient::complete` and `Tool::execute` are synchronous
//! by contract. The host, on the other side of a pipe, cannot answer before it
//! has read the question. So a reader thread owns the read half and hands each
//! answer to whoever is waiting for that id, while the caller keeps the write
//! half and blocks on a per-request channel.
//!
//! # Why correlation, not ordering
//!
//! Tool batches run on a worker pool: several `execute` calls can be in flight
//! at once, and the host may answer them in any order. Correlating by `id`
//! keeps the channel correct under that concurrency without serialising the
//! tools, which is what makes read-only parallel calls still parallel.
//!
//! # Streaming keeps the waiter registered
//!
//! A model answer may arrive as several `model_delta` frames before the
//! terminal `model_reply`. A waiter is released only by a terminal answer; a
//! delta is forwarded to the caller's progress callback and the registration
//! stays.
//!
//! # Failure is terminal
//!
//! A host that stops answering is not a slow host: the pipe closed, or the
//! process died. Every waiter is released with an error and every later request
//! fails immediately, so the loop unwinds instead of hanging on a dead peer.

use super::frame::{read_frame, write_frame, MAX_FRAME_BYTES};
use super::protocol::{
    parse_answer, parse_host_frame, BridgeFrame, ErrorNotice, HostAnswer, HostFrame,
};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// How long one correlated request may wait before it is abandoned.
///
/// A model call or a tool call that has not answered in this long is not going
/// to: the host's own timeout is shorter, and waiting longer only delays the
/// error the model needs to see.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(600);

/// Why a request could not be completed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChannelError {
    /// The peer closed the stream or the writer failed.
    Closed,
    /// No answer arrived inside the deadline.
    Timeout,
    /// The frame could not be encoded.
    Protocol(String),
}

impl std::fmt::Display for ChannelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => f.write_str("the host closed the bridge"),
            Self::Timeout => f.write_str("the host did not answer in time"),
            Self::Protocol(detail) => write!(f, "bridge protocol error: {detail}"),
        }
    }
}

impl std::error::Error for ChannelError {}

/// Frames the host sent on its own initiative, queued for the loop owner.
#[derive(Default)]
struct Control {
    queue: Mutex<VecDeque<HostFrame>>,
    signal: Condvar,
    closed: AtomicBool,
}

impl Control {
    fn push(&self, frame: HostFrame) {
        self.queue
            .lock()
            .expect("control queue poisoned")
            .push_back(frame);
        self.signal.notify_all();
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.signal.notify_all();
    }

    /// Block until a control frame arrives, the deadline passes, or the peer closes.
    ///
    /// `None` means either "nothing yet" or "closed": the caller distinguishes
    /// them with [`Channel::is_closed`], which matters because one is a reason to
    /// keep waiting and the other ends the loop.
    fn next(&self, timeout: Duration) -> Option<HostFrame> {
        let deadline = Instant::now() + timeout;
        let mut queue = self.queue.lock().expect("control queue poisoned");
        loop {
            if let Some(frame) = queue.pop_front() {
                return Some(frame);
            }
            if self.closed.load(Ordering::Acquire) {
                return None;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let (guard, _) = self
                .signal
                .wait_timeout(queue, remaining)
                .expect("control queue poisoned");
            queue = guard;
        }
    }
}

/// One bridge endpoint: a writer, a table of waiters, and a control queue.
pub struct Channel {
    writer: Mutex<Box<dyn Write + Send>>,
    pending: Mutex<HashMap<String, Sender<HostAnswer>>>,
    control: Control,
    closed: AtomicBool,
    timeout: Duration,
}

impl Channel {
    /// Wrap the write half and start the reader thread on the read half.
    ///
    /// The reader thread ends when the stream ends; it never outlives the
    /// process because it holds no ownership of anything the caller needs.
    pub fn start<R, W>(reader: R, writer: W) -> Arc<Self>
    where
        R: BufRead + Send + 'static,
        W: Write + Send + 'static,
    {
        Self::start_with_timeout(reader, writer, DEFAULT_REQUEST_TIMEOUT)
    }

    pub fn start_with_timeout<R, W>(reader: R, writer: W, timeout: Duration) -> Arc<Self>
    where
        R: BufRead + Send + 'static,
        W: Write + Send + 'static,
    {
        let channel = Arc::new(Self {
            writer: Mutex::new(Box::new(writer)),
            pending: Mutex::new(HashMap::new()),
            control: Control::default(),
            closed: AtomicBool::new(false),
            timeout,
        });
        let reader_channel = Arc::clone(&channel);
        std::thread::Builder::new()
            .name("host-bridge-reader".into())
            .spawn(move || reader_channel.read_loop(reader))
            .expect("could not start the bridge reader");
        channel
    }

    fn read_loop<R: BufRead>(&self, mut reader: R) {
        loop {
            match read_frame(&mut reader, MAX_FRAME_BYTES) {
                Ok(Some(value)) => {
                    if !self.dispatch(value) {
                        break;
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    self.report("protocol", error.to_string(), true);
                    break;
                }
            }
        }
        self.close();
    }

    /// Route one incoming frame.
    ///
    /// Presence of `id` decides the family: an answer goes to its waiter, a
    /// control frame goes to the queue. An answer with no waiter is *not* a
    /// failure — it is the late reply to a request that already timed out, and
    /// dropping it keeps the channel usable.
    fn dispatch(&self, value: Value) -> bool {
        if value.get("id").is_none() {
            return match parse_host_frame(value) {
                Ok(frame) => {
                    self.control.push(frame);
                    true
                }
                Err(error) => {
                    self.report("protocol", error, true);
                    false
                }
            };
        }
        let answer = match parse_answer(value) {
            Ok(answer) => answer,
            Err(error) => {
                self.report("protocol", error, true);
                return false;
            }
        };
        let terminal = answer.is_terminal();
        let id = answer.id().to_owned();
        let waiter = self
            .pending
            .lock()
            .expect("pending table poisoned")
            .get(&id)
            .cloned();
        if let Some(waiter) = waiter {
            // A closed waiter means the caller already gave up; the send fails
            // and the answer is dropped.
            let _ = waiter.send(answer);
            if terminal {
                self.pending
                    .lock()
                    .expect("pending table poisoned")
                    .remove(&id);
            }
        }
        true
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        // Dropping every sender releases each waiter with a receive error.
        self.pending.lock().expect("pending table poisoned").clear();
        self.control.close();
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Send one unsolicited frame.
    pub fn send(&self, frame: &BridgeFrame) -> Result<(), ChannelError> {
        if self.is_closed() {
            return Err(ChannelError::Closed);
        }
        let value = serde_json::to_value(frame)
            .map_err(|error| ChannelError::Protocol(error.to_string()))?;
        self.write(&value)
    }

    fn write(&self, value: &Value) -> Result<(), ChannelError> {
        let mut writer = self.writer.lock().expect("bridge writer poisoned");
        write_frame(&mut *writer, value).map_err(|_| {
            self.closed.store(true, Ordering::Release);
            ChannelError::Closed
        })
    }

    /// Send one frame and block for its terminal answer.
    ///
    /// Non-terminal answers with the same id (streaming deltas) are handed to
    /// `on_progress` as they arrive, so a host can paint text before the reply
    /// is complete. The waiter is registered before the write, so an answer
    /// cannot arrive before anyone is listening for it.
    pub fn request_with_progress(
        &self,
        frame: &BridgeFrame,
        id: &str,
        mut on_progress: impl FnMut(&HostAnswer),
    ) -> Result<HostAnswer, ChannelError> {
        self.request_with_timeout(frame, id, self.timeout, &mut on_progress)
    }

    /// Tool deadlines can exceed the model request default; use the declared limit.
    pub fn request_with_timeout(
        &self,
        frame: &BridgeFrame,
        id: &str,
        timeout: Duration,
        mut on_progress: impl FnMut(&HostAnswer),
    ) -> Result<HostAnswer, ChannelError> {
        if self.is_closed() {
            return Err(ChannelError::Closed);
        }
        let (sender, receiver) = mpsc::channel();
        self.pending
            .lock()
            .expect("pending table poisoned")
            .insert(id.to_owned(), sender);
        let value = match serde_json::to_value(frame) {
            Ok(value) => value,
            Err(error) => {
                self.pending
                    .lock()
                    .expect("pending table poisoned")
                    .remove(id);
                return Err(ChannelError::Protocol(error.to_string()));
            }
        };
        if let Err(error) = self.write(&value) {
            self.pending
                .lock()
                .expect("pending table poisoned")
                .remove(id);
            return Err(error);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.pending
                    .lock()
                    .expect("pending table poisoned")
                    .remove(id);
                return Err(ChannelError::Timeout);
            }
            match receiver.recv_timeout(remaining) {
                Ok(answer) => {
                    if answer.is_terminal() {
                        return Ok(answer);
                    }
                    on_progress(&answer);
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.pending
                        .lock()
                        .expect("pending table poisoned")
                        .remove(id);
                    return Err(ChannelError::Timeout);
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.pending
                        .lock()
                        .expect("pending table poisoned")
                        .remove(id);
                    return Err(ChannelError::Closed);
                }
            }
        }
    }

    /// Send one frame and block for its terminal answer, discarding progress.
    pub fn request(&self, frame: &BridgeFrame, id: &str) -> Result<HostAnswer, ChannelError> {
        self.request_with_progress(frame, id, |_| {})
    }

    /// Wait for the next control frame.
    pub fn next_control(&self, timeout: Duration) -> Option<HostFrame> {
        self.control.next(timeout)
    }

    /// Report a failure to the host. Best effort: a closed pipe is already known.
    pub fn report(&self, kind: &str, detail: impl Into<String>, fatal: bool) {
        let _ = self.send(&BridgeFrame::Error(ErrorNotice {
            kind: kind.into(),
            detail: detail.into(),
            fatal,
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_bridge::protocol::{ModelRequest, ToolRequest};
    use serde_json::json;
    use std::io::Cursor;

    /// Two connected in-memory pipes, behaving like stdin/stdout between two
    /// processes without spawning one. The writer is the host's pen; the reader
    /// is what the bridge sees.
    fn pipe_pair() -> (PipeRead, PipeWrite) {
        // `mpsc::channel` yields (sender, receiver): the host writes, the bridge
        // reads, so the sender feeds the writer and the receiver the reader.
        let (write, read) = mpsc::channel::<Vec<u8>>();
        (PipeRead::new(read), PipeWrite::new(write))
    }

    fn model_request(id: &str) -> BridgeFrame {
        BridgeFrame::ModelRequest(ModelRequest {
            id: id.into(),
            messages: Vec::new(),
            tools: Vec::new(),
            model: "route".into(),
            stream: false,
        })
    }

    fn wait_closed(channel: &Channel) -> bool {
        for _ in 0..200 {
            if channel.is_closed() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn a_closed_stream_marks_the_channel_closed() {
        let channel = Channel::start_with_timeout(
            Cursor::new(Vec::new()),
            std::io::sink(),
            Duration::from_millis(50),
        );
        assert!(wait_closed(&channel));
        assert_eq!(
            channel.request(&model_request("m1"), "m1").unwrap_err(),
            ChannelError::Closed
        );
    }

    #[test]
    fn an_unanswered_request_times_out() {
        let (bridge_side, _host_side) = pipe_pair();
        let channel = Channel::start_with_timeout(
            std::io::BufReader::new(bridge_side),
            std::io::sink(),
            Duration::from_millis(40),
        );
        assert_eq!(
            channel.request(&model_request("m1"), "m1").unwrap_err(),
            ChannelError::Timeout
        );
    }

    #[test]
    fn an_explicit_deadline_does_not_use_the_channel_default() {
        let (bridge_side, mut host_side) = pipe_pair();
        let channel = Channel::start_with_timeout(
            std::io::BufReader::new(bridge_side),
            std::io::sink(),
            Duration::from_millis(1),
        );
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            host_side
                .write_all(b"{\"type\":\"model_reply\",\"id\":\"long\"}\n")
                .unwrap();
            host_side.flush().unwrap();
            std::thread::sleep(Duration::from_millis(50));
        });
        let result = channel.request_with_timeout(
            &model_request("long"),
            "long",
            Duration::from_secs(2),
            |_| {},
        );
        assert!(matches!(result, Ok(HostAnswer::ModelReply(_))));
        worker.join().unwrap();
    }

    #[test]
    fn a_matching_answer_reaches_the_waiter() {
        let (bridge_side, mut host_side) = pipe_pair();
        let channel = Channel::start_with_timeout(
            std::io::BufReader::new(bridge_side),
            std::io::sink(),
            Duration::from_secs(2),
        );
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            host_side
                .write_all(b"{\"type\":\"tool_reply\",\"id\":\"t1\",\"content\":\"hi\"}\n")
                .unwrap();
            host_side.flush().unwrap();
        });
        let answer = channel
            .request(
                &BridgeFrame::ToolRequest(ToolRequest {
                    model: "host".into(),
                    agent_uid: "a".into(),
                    depth: 0,
                    id: "t1".into(),
                    call_id: "c1".into(),
                    name: "echo".into(),
                    arguments: json!({}),
                    result_selector: None,
                    timeout_millis: 1000,
                }),
                "t1",
            )
            .unwrap();
        assert!(matches!(answer, HostAnswer::ToolReply(reply) if reply.content == "hi"));
    }

    #[test]
    fn a_delta_is_forwarded_before_the_terminal_reply() {
        let (bridge_side, mut host_side) = pipe_pair();
        let channel = Channel::start_with_timeout(
            std::io::BufReader::new(bridge_side),
            std::io::sink(),
            Duration::from_secs(2),
        );
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            for frame in [
                "{\"type\":\"model_delta\",\"id\":\"m1\",\"text\":\"he\"}",
                "{\"type\":\"model_delta\",\"id\":\"m1\",\"text\":\"llo\"}",
                "{\"type\":\"model_reply\",\"id\":\"m1\"}",
            ] {
                host_side
                    .write_all(format!("{frame}\n").as_bytes())
                    .unwrap();
                host_side.flush().unwrap();
                std::thread::sleep(Duration::from_millis(10));
            }
            std::thread::sleep(Duration::from_millis(50));
        });
        let mut text = String::new();
        let answer = channel
            .request_with_progress(&model_request("m1"), "m1", |progress| {
                if let HostAnswer::ModelDelta(delta) = progress {
                    text.push_str(&delta.text);
                }
            })
            .unwrap();
        assert_eq!(text, "hello");
        assert!(matches!(answer, HostAnswer::ModelReply(_)));
    }

    #[test]
    fn an_unsolicited_frame_lands_on_the_control_queue_in_order() {
        let (bridge_side, mut host_side) = pipe_pair();
        let channel = Channel::start_with_timeout(
            std::io::BufReader::new(bridge_side),
            std::io::sink(),
            Duration::from_secs(2),
        );
        host_side
            .write_all(b"{\"type\":\"abort\"}\n{\"type\":\"shutdown\"}\n")
            .unwrap();
        host_side.flush().unwrap();
        let first = channel
            .next_control(Duration::from_secs(1))
            .expect("the first control frame");
        let second = channel
            .next_control(Duration::from_secs(1))
            .expect("the second control frame");
        assert!(matches!(first, HostFrame::Abort));
        assert!(matches!(second, HostFrame::Shutdown));
    }

    #[test]
    fn a_late_answer_does_not_break_the_channel() {
        let (bridge_side, mut host_side) = pipe_pair();
        let channel = Channel::start_with_timeout(
            std::io::BufReader::new(bridge_side),
            std::io::sink(),
            Duration::from_millis(30),
        );
        assert_eq!(
            channel.request(&model_request("gone"), "gone").unwrap_err(),
            ChannelError::Timeout
        );
        // The host answers the abandoned request anyway, then sends control.
        host_side
            .write_all(b"{\"type\":\"model_reply\",\"id\":\"gone\"}\n{\"type\":\"abort\"}\n")
            .unwrap();
        host_side.flush().unwrap();
        let frame = channel
            .next_control(Duration::from_secs(1))
            .expect("the channel still works");
        assert!(matches!(frame, HostFrame::Abort));
    }

    #[test]
    fn a_malformed_frame_is_reported_and_closes_the_channel() {
        let (bridge_side, mut host_side) = pipe_pair();
        let channel = Channel::start_with_timeout(
            std::io::BufReader::new(bridge_side),
            std::io::sink(),
            Duration::from_millis(50),
        );
        host_side.write_all(b"{\"type\":\"invented\"}\n").unwrap();
        host_side.flush().unwrap();
        assert!(wait_closed(&channel));
    }

    #[test]
    fn an_answer_with_an_unknown_type_closes_the_channel() {
        let (bridge_side, mut host_side) = pipe_pair();
        let channel = Channel::start_with_timeout(
            std::io::BufReader::new(bridge_side),
            std::io::sink(),
            Duration::from_millis(50),
        );
        host_side
            .write_all(b"{\"type\":\"invented\",\"id\":\"x\"}\n")
            .unwrap();
        host_side.flush().unwrap();
        assert!(wait_closed(&channel));
    }

    struct PipeRead {
        frames: mpsc::Receiver<Vec<u8>>,
        buffer: Vec<u8>,
        offset: usize,
    }

    impl PipeRead {
        fn new(frames: mpsc::Receiver<Vec<u8>>) -> Self {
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

    impl std::io::Read for PipeRead {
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

    impl BufRead for PipeRead {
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

    struct PipeWrite {
        frames: Sender<Vec<u8>>,
    }

    impl PipeWrite {
        fn new(frames: Sender<Vec<u8>>) -> Self {
            Self { frames }
        }
    }

    impl Write for PipeWrite {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            let _ = self.frames.send(buffer.to_vec());
            Ok(buffer.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
}

//! Host bridge: run the loop in this process, keep the platform in the host.
//!
//! An Android app already owns credentials, HTTP, streaming, quota, attachments
//! and every tool that needs the device. This module lets that app keep all of
//! it while the loop, the approval order, the workspace jail, the sub-agent
//! hierarchy and the compaction policy move here.
//!
//! # Shape
//!
//! ```text
//! host                                   bridge
//!  |  open  --------------------------->  build runtime
//!  |  <--------------------------  ready
//!  |  run   --------------------------->  loop
//!  |  <-------------------  model_request  |
//!  |  model_reply / model_delta  ------->  |
//!  |  <--------------------  tool_request  |
//!  |  tool_reply  ---------------------->  |
//!  |  <----------------  approval_request  |
//!  |  approval_reply  ------------------>  |
//!  |  <-------------------------  turn_end
//! ```
//!
//! # Modules
//!
//! * [`frame`] — one LF-terminated JSON document per message, with a size cap
//!   and a refusal for truncated documents;
//! * [`protocol`] — the wire types, split into control frames and correlated
//!   answers;
//! * [`channel`] — the reader thread and the waiter table that make a blocking
//!   loop work over a pipe;
//! * [`model`] — a [`crate::model::ModelClient`] that asks the host;
//! * [`tool`] — a [`crate::tool::Tool`] whose body runs in the host;
//! * [`approval`] — an [`crate::tool::ApprovalHandler`] that asks the host;
//! * [`session`] — open, serve turns, stop.
//!
//! # What does *not* cross
//!
//! Credentials, refresh tokens, HTTP clients, provider quirks, attachment bytes
//! and platform permissions stay in the host. Only a finished reply, a tool
//! result and a yes/no decision come back.

pub mod approval;
pub mod channel;
pub mod frame;
pub mod model;
pub mod protocol;
pub mod session;
mod subagents;
pub mod tool;

pub use approval::HostApprovalHandler;
pub use channel::{Channel, ChannelError, DEFAULT_REQUEST_TIMEOUT};
pub use model::HostModelClient;
pub use protocol::{
    parse_answer, parse_host_frame, ApprovalReply, ApprovalRequest, BridgeFrame, ErrorNotice,
    HostAnswer, HostFrame, HostToolSpec, LoopLimits, ModelDelta, ModelError, ModelReply,
    ModelRequest, OpenRequest, ReadyNotice, ToolReply, ToolRequest, TurnEnd, WorkspaceRequest,
    MAX_BODY_BYTES, PROTOCOL_VERSION,
};
pub use session::{serve, SessionEnd};
pub use tool::{builtin_workspace_tool_names, register_host_tools, HostTool};

/// Serve a bridge over the process's own stdin and stdout.
///
/// This is what the `bridge` subcommand calls. Both directions are line-buffered
/// so a frame is never held back waiting for a full block.
pub fn serve_stdio() -> SessionEnd {
    let channel = Channel::start(
        std::io::BufReader::new(std::io::stdin()),
        std::io::BufWriter::new(std::io::stdout()),
    );
    serve(channel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::mpsc;

    /// The smallest possible host: one pipe in, one pipe out.
    ///
    /// The end-to-end behaviour lives in `tests/host_bridge.rs`; this only pins
    /// the frame contract that the module's own documentation promises.
    #[test]
    fn a_model_request_round_trips_over_one_pipe() {
        let (to_bridge, to_bridge_rx) = mpsc::channel::<Vec<u8>>();
        let (from_bridge_tx, from_bridge_rx) = mpsc::channel::<Vec<u8>>();

        let channel = Channel::start_with_timeout(
            TestReader::new(to_bridge_rx),
            TestWriter::new(from_bridge_tx),
            std::time::Duration::from_secs(5),
        );

        let host = std::thread::spawn(move || {
            let frame = read_json(&from_bridge_rx);
            assert_eq!(frame["type"], "model_request");
            let id = frame["id"].as_str().unwrap().to_owned();
            let reply = json!({
                "type": "model_reply",
                "id": id,
                "message": {"role": "assistant", "content": "hello"}
            });
            to_bridge
                .send(format!("{reply}\n").into_bytes())
                .expect("the bridge is listening");
            std::thread::sleep(std::time::Duration::from_millis(100));
        });

        let answer = channel
            .request(
                &BridgeFrame::ModelRequest(ModelRequest {
                    id: "model-1".into(),
                    messages: Vec::new(),
                    tools: Vec::new(),
                    model: "route".into(),
                    stream: false,
                }),
                "model-1",
            )
            .expect("the host answered");
        host.join().unwrap();
        assert!(matches!(answer, HostAnswer::ModelReply(_)));
    }

    fn read_json(frames: &mpsc::Receiver<Vec<u8>>) -> serde_json::Value {
        let bytes = frames.recv().expect("a frame from the bridge");
        let text = String::from_utf8(bytes).unwrap();
        serde_json::from_str(text.trim_end()).unwrap()
    }

    struct TestReader {
        frames: std::sync::mpsc::Receiver<Vec<u8>>,
        buffer: Vec<u8>,
        offset: usize,
    }

    impl TestReader {
        fn new(frames: std::sync::mpsc::Receiver<Vec<u8>>) -> Self {
            Self {
                frames,
                buffer: Vec::new(),
                offset: 0,
            }
        }
    }

    impl std::io::Read for TestReader {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            while self.offset >= self.buffer.len() {
                match self.frames.recv() {
                    Ok(next) => {
                        self.buffer = next;
                        self.offset = 0;
                    }
                    Err(_) => return Ok(0),
                }
            }
            let count = out.len().min(self.buffer.len() - self.offset);
            out[..count].copy_from_slice(&self.buffer[self.offset..self.offset + count]);
            self.offset += count;
            Ok(count)
        }
    }

    impl std::io::BufRead for TestReader {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            while self.offset >= self.buffer.len() {
                match self.frames.recv() {
                    Ok(next) => {
                        self.buffer = next;
                        self.offset = 0;
                    }
                    Err(_) => return Ok(&[]),
                }
            }
            Ok(&self.buffer[self.offset..])
        }

        fn consume(&mut self, amount: usize) {
            self.offset = (self.offset + amount).min(self.buffer.len());
        }
    }

    struct TestWriter {
        frames: std::sync::mpsc::Sender<Vec<u8>>,
    }

    impl TestWriter {
        fn new(frames: std::sync::mpsc::Sender<Vec<u8>>) -> Self {
            Self { frames }
        }
    }

    impl std::io::Write for TestWriter {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            let _ = self.frames.send(buffer.to_vec());
            Ok(buffer.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
}

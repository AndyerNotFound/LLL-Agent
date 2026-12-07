//! Approval decisions, taken by the host.
//!
//! The loop asks a [`crate::tool::ApprovalHandler`] before running a tool that
//! declares `requires_approval`. In a host-driven session the answer belongs to
//! the person holding the phone, so the handler forwards the question and blocks.
//!
//! # Fail closed
//!
//! A bridge that cannot deliver the question, or that gets no answer in time,
//! denies the call. The alternative — approving because the platform was slow —
//! turns a transport hiccup into an unapproved write. The refusal text names the
//! reason so the model can say something useful instead of retrying blindly.

use super::channel::Channel;
use super::protocol::{ApprovalRequest, BridgeFrame, HostAnswer};
use crate::tool::{ApprovalHandler, ToolApproval};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub struct HostApprovalHandler {
    channel: Arc<Channel>,
    sequence: AtomicU64,
}

impl HostApprovalHandler {
    pub fn new(channel: Arc<Channel>) -> Self {
        Self {
            channel,
            sequence: AtomicU64::new(1),
        }
    }
}

impl ApprovalHandler for HostApprovalHandler {
    fn approve(&self, request: &ToolApproval) -> bool {
        let id = format!("approval-{}", self.sequence.fetch_add(1, Ordering::Relaxed));
        let frame = BridgeFrame::ApprovalRequest(ApprovalRequest {
            id: id.clone(),
            agent_uid: request.agent_id.clone(),
            call_id: None,
            tool_name: request.tool_name.clone(),
            arguments: request.arguments.clone(),
            depth: request.depth,
        });
        match self.channel.request(&frame, &id) {
            Ok(HostAnswer::ApprovalReply(reply)) => reply.approved,
            // Denying is the safe reading of every unexpected outcome: a wrong
            // answer here cannot be undone by the model.
            Ok(_) => false,
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::ToolApproval;
    use serde_json::json;
    use std::io::{Cursor, Write};
    use std::time::Duration;

    fn closed_channel() -> Arc<Channel> {
        let channel = Channel::start_with_timeout(
            Cursor::new(Vec::new()),
            std::io::sink(),
            Duration::from_millis(20),
        );
        for _ in 0..200 {
            if channel.is_closed() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        channel
    }

    fn request() -> ToolApproval {
        ToolApproval {
            session_id: "s".into(),
            agent_id: "a".into(),
            depth: 0,
            tool_name: "workspace_write_file".into(),
            arguments: json!({"path": "/workspace/a.txt"}),
        }
    }

    #[test]
    fn a_closed_bridge_denies_the_call() {
        let handler = HostApprovalHandler::new(closed_channel());
        assert!(!handler.approve(&request()));
    }

    #[test]
    fn a_silent_host_denies_the_call_rather_than_approving_it() {
        let (bridge_side, _host_side) = pipe_pair();
        let channel = Channel::start_with_timeout(
            std::io::BufReader::new(bridge_side),
            std::io::sink(),
            Duration::from_millis(30),
        );
        let handler = HostApprovalHandler::new(channel);
        assert!(!handler.approve(&request()));
    }

    #[test]
    fn an_explicit_approval_is_honoured() {
        let (bridge_side, mut host_side) = pipe_pair();
        let channel = Channel::start_with_timeout(
            std::io::BufReader::new(bridge_side),
            std::io::sink(),
            Duration::from_secs(2),
        );
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            host_side
                .write_all(
                    b"{\"type\":\"approval_reply\",\"id\":\"approval-1\",\"approved\":true}\n",
                )
                .unwrap();
            host_side.flush().unwrap();
            std::thread::sleep(Duration::from_millis(60));
        });
        let handler = HostApprovalHandler::new(channel);
        assert!(handler.approve(&request()));
    }

    #[test]
    fn an_explicit_denial_is_honoured() {
        let (bridge_side, mut host_side) = pipe_pair();
        let channel = Channel::start_with_timeout(
            std::io::BufReader::new(bridge_side),
            std::io::sink(),
            Duration::from_secs(2),
        );
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            host_side
                .write_all(
                    b"{\"type\":\"approval_reply\",\"id\":\"approval-1\",\"approved\":false,\"reason\":\"not now\"}\n",
                )
                .unwrap();
            host_side.flush().unwrap();
            std::thread::sleep(Duration::from_millis(60));
        });
        let handler = HostApprovalHandler::new(channel);
        assert!(!handler.approve(&request()));
    }

    #[test]
    fn a_reply_of_the_wrong_kind_denies_the_call() {
        let (bridge_side, mut host_side) = pipe_pair();
        let channel = Channel::start_with_timeout(
            std::io::BufReader::new(bridge_side),
            std::io::sink(),
            Duration::from_secs(2),
        );
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            host_side
                .write_all(b"{\"type\":\"tool_reply\",\"id\":\"approval-1\",\"content\":\"ok\"}\n")
                .unwrap();
            host_side.flush().unwrap();
            std::thread::sleep(Duration::from_millis(60));
        });
        let handler = HostApprovalHandler::new(channel);
        assert!(!handler.approve(&request()));
    }

    fn pipe_pair() -> (PipeRead, PipeWrite) {
        // `mpsc::channel` yields (sender, receiver): the host writes, the
        // bridge reads, so the sender feeds the writer and the receiver the
        // reader.
        let (write, read) = std::sync::mpsc::channel::<Vec<u8>>();
        (PipeRead::new(read), PipeWrite::new(write))
    }

    struct PipeRead {
        frames: std::sync::mpsc::Receiver<Vec<u8>>,
        buffer: Vec<u8>,
        offset: usize,
    }

    impl PipeRead {
        fn new(frames: std::sync::mpsc::Receiver<Vec<u8>>) -> Self {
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

    impl std::io::BufRead for PipeRead {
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
        frames: std::sync::mpsc::Sender<Vec<u8>>,
    }

    impl PipeWrite {
        fn new(frames: std::sync::mpsc::Sender<Vec<u8>>) -> Self {
            Self { frames }
        }
    }

    impl std::io::Write for PipeWrite {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            let _ = self.frames.send(buffer.to_vec());
            Ok(buffer.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
}

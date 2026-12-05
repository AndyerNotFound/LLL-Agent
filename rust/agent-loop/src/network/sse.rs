//! Incremental Server-Sent Events (SSE) framing for streamed responses.
//!
//! This is transport framing, not provider semantics: it knows `data:`/`event:`
//! lines and nothing about any vendor. Provider codecs consume [`Frame`]s from
//! here and add their own event meaning.
//!
//! The framer is fed arbitrary byte slices, in any split, and yields one
//! [`Frame`] per complete event. It supports the parts of the SSE grammar that
//! model providers actually emit:
//!
//! * `\n` and `\r\n` line terminators, including `\r\n` split across chunks;
//! * comments and keep-alive lines starting with `:` (Anthropic `ping` frames
//!   and reverse-proxy heartbeats);
//! * several `data:` lines in one event, joined with `\n`;
//! * `event:` and `id:` fields, an unknown field is ignored;
//! * a final event whose terminating blank line only arrives at EOF.
//!
//! Multi-byte UTF-8 sequences never have to fall on a chunk boundary: bytes are
//! accumulated until a line terminator is seen and only complete lines are
//! decoded. Buffering is bounded by [`MAX_EVENT_BYTES`] per line and per event
//! payload, so a hostile or broken server cannot grow the decoder without
//! bound; the total stream is additionally bounded by the transport's response
//! size limit.

use crate::model::{ModelFailure, ModelFailureKind};

/// Upper bound for one buffered SSE line or one event's joined `data:` payload.
pub const MAX_EVENT_BYTES: usize = 1024 * 1024;

/// One dispatched SSE event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    /// Value of the `event:` field, when the stream names its events.
    pub event: Option<String>,
    /// Joined `data:` payload, without the trailing newline.
    pub data: String,
    /// Value of the `id:` field (unused by the provider protocols here).
    pub id: Option<String>,
}

fn too_large() -> ModelFailure {
    ModelFailure::new(
        ModelFailureKind::Fatal,
        "stream event exceeded the decoder buffer limit",
    )
}

fn not_utf8() -> ModelFailure {
    ModelFailure::new(ModelFailureKind::Fatal, "stream is not valid UTF-8")
}

/// Streaming SSE frame splitter. Feed bytes with [`Framer::push`], then call
/// [`Framer::finish`] once EOF is reached.
pub struct Framer {
    line: Vec<u8>,
    data: Vec<u8>,
    event: Option<String>,
    id: Option<String>,
}

impl Default for Framer {
    fn default() -> Self {
        Self::new()
    }
}

impl Framer {
    pub fn new() -> Self {
        Self {
            line: Vec::new(),
            data: Vec::new(),
            event: None,
            id: None,
        }
    }

    /// Consume the next chunk; every completed event is handed to `on_frame`.
    pub fn push(
        &mut self,
        chunk: &[u8],
        on_frame: &mut dyn FnMut(Frame) -> Result<(), ModelFailure>,
    ) -> Result<(), ModelFailure> {
        let mut start = 0;
        for (offset, byte) in chunk.iter().enumerate() {
            if *byte == b'\n' {
                self.push_line(&chunk[start..offset], on_frame)?;
                start = offset + 1;
            }
        }
        let rest = &chunk[start..];
        if !rest.is_empty() {
            if self.line.len() + rest.len() > MAX_EVENT_BYTES {
                return Err(too_large());
            }
            self.line.extend_from_slice(rest);
        }
        Ok(())
    }

    /// Flush the final line and any pending event at EOF.
    pub fn finish(
        &mut self,
        on_frame: &mut dyn FnMut(Frame) -> Result<(), ModelFailure>,
    ) -> Result<(), ModelFailure> {
        if !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            self.push_line(&line, on_frame)?;
        }
        self.dispatch(on_frame)
    }

    fn push_line(
        &mut self,
        continuation: &[u8],
        on_frame: &mut dyn FnMut(Frame) -> Result<(), ModelFailure>,
    ) -> Result<(), ModelFailure> {
        let mut bytes = std::mem::take(&mut self.line);
        if bytes.len() + continuation.len() > MAX_EVENT_BYTES {
            return Err(too_large());
        }
        bytes.extend_from_slice(continuation);
        if let Some(stripped) = bytes.strip_suffix(b"\r") {
            bytes.truncate(stripped.len());
        }
        if bytes.is_empty() {
            return self.dispatch(on_frame);
        }
        if bytes.first() == Some(&b':') {
            // Comment or keep-alive; never part of an event payload.
            return Ok(());
        }
        let line = std::str::from_utf8(&bytes).map_err(|_| not_utf8())?;
        let (field, value) = match line.find(':') {
            Some(index) => {
                let value = &line[index + 1..];
                (&line[..index], value.strip_prefix(' ').unwrap_or(value))
            }
            None => (line, ""),
        };
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => {
                if self.data.len() + value.len() + 1 > MAX_EVENT_BYTES {
                    return Err(too_large());
                }
                if !self.data.is_empty() {
                    self.data.push(b'\n');
                }
                self.data.extend_from_slice(value.as_bytes());
            }
            "id" => self.id = Some(value.to_string()),
            // `retry` and unknown fields carry no model data.
            _ => {}
        }
        Ok(())
    }

    fn dispatch(
        &mut self,
        on_frame: &mut dyn FnMut(Frame) -> Result<(), ModelFailure>,
    ) -> Result<(), ModelFailure> {
        if self.data.is_empty() {
            // A blank line ends the current event; `event`/`id` without data
            // (for example `event: ping`) produce no frame.
            self.event = None;
            self.id = None;
            return Ok(());
        }
        let data = std::mem::take(&mut self.data);
        let data = String::from_utf8(data).map_err(|_| not_utf8())?;
        let frame = Frame {
            event: self.event.take(),
            data,
            id: self.id.take(),
        };
        on_frame(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(framer: &mut Framer, chunks: &[&[u8]]) -> Result<Vec<Frame>, ModelFailure> {
        let mut frames = Vec::new();
        for chunk in chunks {
            framer.push(chunk, &mut |frame| {
                frames.push(frame);
                Ok(())
            })?;
        }
        framer.finish(&mut |frame| {
            frames.push(frame);
            Ok(())
        })?;
        Ok(frames)
    }

    #[test]
    fn parses_events_with_lf_and_crlf_terminators() {
        let mut framer = Framer::new();
        let frames = collect(
            &mut framer,
            &[
                b"event: message_start\r\ndata: {\"a\":1}\r\n\r\n",
                b"data: {\"b\":2}\n\n",
            ],
        )
        .unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].event.as_deref(), Some("message_start"));
        assert_eq!(frames[0].data, "{\"a\":1}");
        assert_eq!(frames[1].event, None);
        assert_eq!(frames[1].data, "{\"b\":2}");
    }

    #[test]
    fn joins_multiple_data_lines_and_skips_comments() {
        let mut framer = Framer::new();
        let frames = collect(
            &mut framer,
            &[b": keep-alive\n\ndata: line1\ndata: line2\n\nevent: ping\n\n"],
        )
        .unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].data, "line1\nline2");
    }

    #[test]
    fn survives_arbitrary_byte_splits_including_multibyte_utf8() {
        let payload = "data: {\"text\":\"héllo → 世界\"}\n\n";
        let bytes = payload.as_bytes();
        let mut framer = Framer::new();
        let chunks: Vec<&[u8]> = (0..bytes.len())
            .map(|index| &bytes[index..=index])
            .collect();
        let frames = collect(&mut framer, &chunks).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].data, "{\"text\":\"héllo → 世界\"}");
    }

    #[test]
    fn dispatches_a_final_event_that_never_got_its_blank_line() {
        let mut framer = Framer::new();
        let frames = collect(&mut framer, &[b"data: {\"done\":true}"]).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].data, "{\"done\":true}");
    }

    #[test]
    fn oversized_events_are_rejected() {
        let mut framer = Framer::new();
        let payload = vec![b'x'; MAX_EVENT_BYTES + 2];
        let mut chunk = Vec::from(&b"data: "[..]);
        chunk.extend_from_slice(&payload);
        chunk.push(b'\n');
        let error = framer
            .push(&chunk, &mut |_frame| Ok(()))
            .expect_err("oversized event must fail");
        assert_eq!(error.kind, ModelFailureKind::Fatal);
    }

    #[test]
    fn invalid_utf8_lines_are_rejected() {
        let mut framer = Framer::new();
        let error = framer
            .push(b"data: \xff\xfe\n\n", &mut |_frame| Ok(()))
            .expect_err("invalid UTF-8 must fail");
        assert_eq!(error.kind, ModelFailureKind::Fatal);
    }
}

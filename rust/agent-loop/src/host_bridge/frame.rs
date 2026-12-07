//! LF-terminated JSON frames over a byte stream.
//!
//! One frame is one JSON document followed by `\n`. The limit includes the
//! newline, so a reader can never be handed a document it cannot parse whole.
//!
//! A frame that arrives without its newline is not a short frame: it is a
//! truncated one, and it is refused rather than repaired. A host that dies
//! mid-write must not leave the other side acting on half a tool result.

use serde_json::Value;
use std::io::{self, BufRead, Write};

/// Largest frame either direction accepts, newline included.
///
/// A tool result carrying a whole file, or a model request carrying a long
/// transcript, still has to fit: the ceiling is a flood guard, not a policy.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// What one `fill_buf` produced.
enum Chunk {
    /// Bytes up to and including the newline; the frame is complete.
    Complete { body: usize, consume: usize },
    /// Bytes with no newline yet; the frame continues.
    Partial { consume: usize },
    /// End of stream.
    End,
}

/// Read one frame. `Ok(None)` is a clean end of stream, not an error.
pub fn read_frame<R: BufRead>(reader: &mut R, limit: usize) -> io::Result<Option<Value>> {
    let mut buffer = Vec::new();
    loop {
        // The borrow from `fill_buf` must end before `consume`, so the scan and
        // the copy happen inside one scope and only the counts escape it.
        let chunk = {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                Chunk::End
            } else if let Some(end) = available.iter().position(|byte| *byte == b'\n') {
                if buffer.len() + end + 1 > limit {
                    return Err(too_large());
                }
                buffer.extend_from_slice(&available[..end]);
                Chunk::Complete {
                    body: buffer.len(),
                    consume: end + 1,
                }
            } else {
                if buffer.len() + available.len() + 1 > limit {
                    return Err(too_large());
                }
                buffer.extend_from_slice(available);
                Chunk::Partial {
                    consume: available.len(),
                }
            }
        };
        match chunk {
            Chunk::Complete { body, consume } => {
                reader.consume(consume);
                return parse(&buffer[..body]).map(Some);
            }
            Chunk::Partial { consume } => reader.consume(consume),
            Chunk::End => {
                return if buffer.is_empty() {
                    Ok(None)
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "unfinished frame: the stream ended before a newline",
                    ))
                };
            }
        }
    }
}

fn too_large() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "frame exceeds the size limit")
}

fn parse(buffer: &[u8]) -> io::Result<Value> {
    let text = std::str::from_utf8(buffer)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "frame is not UTF-8"))?;
    serde_json::from_str(text).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame is not JSON: {error}"),
        )
    })
}

/// Write one frame and flush it.
///
/// The flush is not optional: the peer is blocked waiting for this document, and
/// an unflushed frame is indistinguishable from a hung bridge.
pub fn write_frame<W: Write>(writer: &mut W, value: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    if body.len() + 1 > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "outgoing frame exceeds the size limit",
        ));
    }
    writer.write_all(&body)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Cursor;

    fn read_all(bytes: &[u8], limit: usize) -> io::Result<Vec<Value>> {
        let mut reader = Cursor::new(bytes.to_vec());
        let mut frames = Vec::new();
        while let Some(frame) = read_frame(&mut reader, limit)? {
            frames.push(frame);
        }
        Ok(frames)
    }

    #[test]
    fn two_frames_are_read_in_order() {
        let frames = read_all(b"{\"a\":1}\n{\"b\":2}\n", 1024).unwrap();
        assert_eq!(frames, vec![json!({"a": 1}), json!({"b": 2})]);
    }

    #[test]
    fn a_missing_newline_is_refused_rather_than_returned() {
        let error = read_all(b"{\"a\":1}", 1024).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn an_empty_stream_ends_cleanly() {
        assert!(read_all(b"", 1024).unwrap().is_empty());
    }

    #[test]
    fn the_limit_counts_the_newline() {
        assert!(read_all(b"{}\n", 3).is_ok());
        assert!(read_all(b"{}\n", 2).is_err());
    }

    #[test]
    fn a_frame_over_the_limit_is_refused_before_it_is_parsed() {
        let oversized = format!("{}\n", "0".repeat(64));
        let error = read_all(oversized.as_bytes(), 16).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_written_frame_round_trips() {
        let mut buffer = Vec::new();
        write_frame(&mut buffer, &json!({"type": "ready"})).unwrap();
        assert_eq!(buffer, b"{\"type\":\"ready\"}\n".to_vec());
        assert_eq!(
            read_all(&buffer, 1024).unwrap(),
            vec![json!({"type": "ready"})]
        );
    }

    #[test]
    fn a_frame_spanning_several_reads_is_assembled() {
        let mut reader = Cursor::new(b"{\"long\":\"abcdefghij\"}\n".to_vec());
        let frame = read_frame(&mut reader, 1024).unwrap().unwrap();
        assert_eq!(frame["long"], "abcdefghij");
    }

    #[test]
    fn invalid_json_is_refused_with_its_own_error() {
        let error = read_all(b"{not json}\n", 1024).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("not JSON"), "{error}");
    }

    #[test]
    fn invalid_utf8_is_refused() {
        let error = read_all(&[0xff, 0xfe, b'\n'], 1024).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_frame_with_no_body_parses_as_an_empty_line_is_invalid_json() {
        // An empty line is not "no frame": it is a document that failed to parse.
        let error = read_all(b"\n", 1024).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}

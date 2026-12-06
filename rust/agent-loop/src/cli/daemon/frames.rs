//! One LF-terminated JSON document per connection; limits include the LF.
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

pub(super) const IO_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const FOREGROUND_TIMEOUT: Duration = Duration::from_secs(300);
pub(super) const CLIENT_TIMEOUT: Duration = Duration::from_secs(330);

fn remaining(deadline: Instant) -> io::Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(io::Error::new(io::ErrorKind::TimedOut, "IPC deadline"))
    } else {
        Ok(left)
    }
}

pub(super) fn read_frame(
    stream: &mut UnixStream,
    limit: usize,
    timeout: Duration,
) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut frame = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        if frame.len() >= limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "IPC frame limit",
            ));
        }
        stream.set_read_timeout(Some(remaining(deadline)?))?;
        let capacity = buffer.len().min(limit - frame.len());
        let count = match stream.read(&mut buffer[..capacity]) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unfinished IPC frame",
            ));
        }
        if let Some(end) = buffer[..count].iter().position(|byte| *byte == b'\n') {
            // Do not accept pipelining/trailing documents already in this read.
            if end + 1 != count {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "extra IPC data"));
            }
            frame.extend_from_slice(&buffer[..end]);
            return Ok(frame);
        }
        frame.extend_from_slice(&buffer[..count]);
    }
}

pub(super) fn write_frame(stream: &mut UnixStream, mut bytes: &[u8]) -> io::Result<()> {
    let deadline = Instant::now() + IO_TIMEOUT;
    while !bytes.is_empty() {
        stream.set_write_timeout(Some(remaining(deadline)?))?;
        let count = match stream.write(bytes) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "IPC write stopped",
            ));
        }
        bytes = &bytes[count..];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Shutdown;

    #[test]
    fn exact_limit_requires_newline_and_rejects_truncation_and_extra_data() {
        for (bytes, limit, good) in [
            (&b"{}\n"[..], 3, true),
            (&b"{}\n"[..], 2, false),
            (&b"{}"[..], 3, false),
            (&b"{}\n{}\n"[..], 20, false),
        ] {
            let (mut reader, mut writer) = UnixStream::pair().unwrap();
            writer.write_all(bytes).unwrap();
            writer.shutdown(Shutdown::Write).unwrap();
            assert_eq!(read_frame(&mut reader, limit, IO_TIMEOUT).is_ok(), good);
        }
    }

    #[test]
    fn a_silent_peer_has_a_finite_deadline() {
        let (mut reader, _writer) = UnixStream::pair().unwrap();
        let started = Instant::now();
        assert!(read_frame(&mut reader, 1024, Duration::from_millis(30)).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}

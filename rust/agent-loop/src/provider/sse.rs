use serde_json::Value;

/// Small protocol-neutral SSE event decoder. Provider-specific state machines own event
/// interpretation and limits remain enforced by the shared NetworkClient response cap.
#[derive(Default)]
pub(super) struct Decoder {
    line: Vec<u8>,
    data: String,
    event: Option<String>,
    has_data: bool,
    after_cr: bool,
    saw_line: bool,
    done: bool,
}

impl Decoder {
    pub(super) fn push(
        &mut self,
        bytes: &[u8],
        on_event: &mut dyn FnMut(Option<&str>, &str) -> Result<(), String>,
    ) -> Result<bool, String> {
        for &byte in bytes {
            if self.done {
                break;
            }
            if std::mem::take(&mut self.after_cr) && byte == b'\n' {
                continue;
            }
            if byte == b'\r' || byte == b'\n' {
                self.after_cr = byte == b'\r';
                self.read_line(on_event)?;
            } else {
                self.line.push(byte);
            }
        }
        Ok(self.done)
    }

    pub(super) fn finish(
        mut self,
        on_event: &mut dyn FnMut(Option<&str>, &str) -> Result<(), String>,
    ) -> Result<(), String> {
        if !self.done {
            if !self.line.is_empty() {
                self.read_line(on_event)?;
            }
            self.emit_event(on_event)?;
        }
        Ok(())
    }

    fn read_line(
        &mut self,
        on_event: &mut dyn FnMut(Option<&str>, &str) -> Result<(), String>,
    ) -> Result<(), String> {
        let line = std::str::from_utf8(&self.line).map_err(|_| "invalid SSE event stream")?;
        let line = if std::mem::replace(&mut self.saw_line, true) {
            line
        } else {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        };
        if line.is_empty() {
            self.line.clear();
            return self.emit_event(on_event);
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "data" => {
                if self.has_data {
                    self.data.push('\n');
                }
                self.has_data = true;
                self.data.push_str(value);
                if self.data.trim() == "[DONE]" {
                    self.done = true;
                }
            }
            "event" => self.event = Some(value.to_owned()),
            _ => {}
        }
        self.line.clear();
        Ok(())
    }

    fn emit_event(
        &mut self,
        on_event: &mut dyn FnMut(Option<&str>, &str) -> Result<(), String>,
    ) -> Result<(), String> {
        if std::mem::take(&mut self.has_data) {
            let event = self.event.take();
            let data = std::mem::take(&mut self.data);
            if data.trim() != "[DONE]" {
                on_event(event.as_deref(), &data)?;
            }
        } else {
            self.event = None;
        }
        Ok(())
    }
}

pub(super) fn read_stream(
    mut response: crate::network::NetworkStreamResponse,
    on_event: &mut dyn FnMut(Option<&str>, &str) -> Result<(), String>,
) -> Result<usize, crate::model::ModelFailure> {
    if !response.status.is_success() {
        let buffered = response.collect().map_err(super::network_failure)?;
        let status = buffered.status;
        let retries = buffered.attempts.saturating_sub(1);
        let body = String::from_utf8_lossy(&buffered.body);
        return Err(super::http_failure(status, &body, retries));
    }
    let retries = response.attempts.saturating_sub(1);
    let mut decoder = Decoder::default();
    while let Some(chunk) = response.next_chunk().map_err(super::network_failure)? {
        if decoder
            .push(&chunk, on_event)
            .map_err(|_| crate::model::ModelFailure::new(crate::model::ModelFailureKind::Fatal, "invalid provider event stream"))?
        {
            break;
        }
    }
    decoder.finish(on_event).map_err(|_| {
        crate::model::ModelFailure::new(
            crate::model::ModelFailureKind::Fatal,
            "invalid provider event stream",
        )
    })?;
    Ok(retries)
}

pub(super) fn json_event(data: &str) -> Result<Value, crate::model::ModelFailure> {
    super::parse_json(data)
}

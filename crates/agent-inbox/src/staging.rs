use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::Arc,
};

use uuid::Uuid;

use crate::{HistoryMessage, InboxError, MessageKind};

const TRUNCATION_MARKER: &str = "\n[truncated]";
const SHORT_MARKER: &str = "...";

#[derive(Clone, Copy)]
pub(crate) struct PayloadText<'a> {
    prefix: &'a str,
    suffix: &'static str,
}

impl<'a> PayloadText<'a> {
    pub fn new(text: &'a str) -> Self {
        Self {
            prefix: text,
            suffix: "",
        }
    }

    pub fn capped(text: &'a str, limit: usize) -> Self {
        if text.len() <= limit {
            return Self::new(text);
        }
        let suffix = if limit >= TRUNCATION_MARKER.len() {
            TRUNCATION_MARKER
        } else {
            &SHORT_MARKER[..limit.min(SHORT_MARKER.len())]
        };
        let mut end = limit - suffix.len();
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        Self {
            prefix: &text[..end],
            suffix,
        }
    }

    pub fn len(self) -> usize {
        self.prefix.len() + self.suffix.len()
    }

    fn into_boxed_str(self) -> Box<str> {
        if self.suffix.is_empty() {
            return self.prefix.into();
        }
        let mut text = String::with_capacity(self.len());
        text.push_str(self.prefix);
        text.push_str(self.suffix);
        text.into_boxed_str()
    }
}

pub(crate) enum Submission<'a, T> {
    Ready(T),
    Spill {
        token: Uuid,
        directory: Arc<Path>,
        text: PayloadText<'a>,
    },
}

pub(crate) struct SpillFile {
    file: File,
    len: usize,
}

impl SpillFile {
    pub fn write(directory: &Path, text: PayloadText<'_>) -> Result<Self, InboxError> {
        Self::write_text(directory, text).map_err(|error| InboxError::SpillWrite(error.kind()))
    }

    fn write_text(directory: &Path, text: PayloadText<'_>) -> io::Result<Self> {
        let mut file = tempfile::tempfile_in(directory)?;
        file.write_all(text.prefix.as_bytes())?;
        file.write_all(text.suffix.as_bytes())?;
        Ok(Self {
            file,
            len: text.len(),
        })
    }

    pub fn read(&mut self) -> Result<Box<str>, InboxError> {
        self.read_text()
            .map(String::into_boxed_str)
            .map_err(|error| InboxError::SpillRead(error.kind()))
    }

    fn read_text(&mut self) -> io::Result<String> {
        self.file.seek(SeekFrom::Start(0))?;
        let mut bytes = vec![0; self.len];
        self.file.read_exact(&mut bytes)?;
        String::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData.into())
    }
}

pub(crate) struct StagedMessage {
    pub message: HistoryMessage,
    pub spill: Option<SpillFile>,
}

impl StagedMessage {
    pub fn empty(kind: MessageKind) -> Self {
        Self {
            message: HistoryMessage::new(kind, ""),
            spill: None,
        }
    }

    pub fn resident(kind: MessageKind, text: PayloadText<'_>) -> Self {
        let mut staged = Self::empty(kind);
        staged.message.payload = text.into_boxed_str();
        staged
    }

    pub fn spilled(id: Uuid, kind: MessageKind, spill: SpillFile) -> Self {
        Self {
            message: HistoryMessage {
                id,
                kind,
                payload: "".into(),
            },
            spill: Some(spill),
        }
    }

    pub fn payload_bytes(&self) -> usize {
        self.spill
            .as_ref()
            .map_or_else(|| self.memory_bytes(), |spill| spill.len)
    }

    pub fn memory_bytes(&self) -> usize {
        self.message.payload.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spill_can_be_read_again_and_rejects_a_short_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut spill = SpillFile::write(dir.path(), PayloadText::new("大段文字")).unwrap();
        assert_eq!(spill.read().unwrap().as_ref(), "大段文字");
        assert_eq!(spill.read().unwrap().as_ref(), "大段文字");
        spill.file.set_len(1).unwrap();
        assert_eq!(
            spill.read(),
            Err(InboxError::SpillRead(io::ErrorKind::UnexpectedEof))
        );
    }
}

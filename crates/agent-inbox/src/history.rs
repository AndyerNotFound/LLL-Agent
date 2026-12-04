use std::{path::Path, time::Duration};

use rusqlite::{Connection, OpenFlags, Row, limits::Limit, params, types::ValueRef};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    AgentAddress, HistoryMessage, MessageKind, ReplyStatus, ToolCallId, ToolOutcome, ToolRejection,
    model::{MAX_MESSAGES, MAX_PAYLOAD_BYTES, validate_identifier},
};

const MAX_READ_ROWS: u32 = 256;
const MAX_SQLITE_ROW_BYTES: i32 = MAX_PAYLOAD_BYTES as i32 + 4096;
const INSERT_MESSAGE: &str = "INSERT INTO agent_inbox_history
    (session_id, agent_id, message_id, kind, call_uid, provider_id, status, payload)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
    ON CONFLICT(message_id) DO NOTHING";

pub trait HistoryStore {
    type Error;

    /// Commits the entire selection in the given order as one durable transaction.
    /// Retrying the same message IDs and contents must succeed without appending
    /// duplicates. Reusing an ID for different contents or another agent must fail.
    fn commit(
        &mut self,
        address: &AgentAddress,
        messages: &[HistoryMessage],
    ) -> Result<(), Self::Error>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryEntry {
    pub sequence: i64,
    pub message: HistoryMessage,
}

#[derive(Debug, Error)]
pub enum SqliteHistoryError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("history ID {0} already exists with different contents or ownership")]
    ConflictingMessage(Uuid),
    #[error("invalid event in history at sequence {0}")]
    InvalidRecord(i64),
    #[error("invalid provider call ID on history event {0}")]
    InvalidMessage(Uuid),
    #[error("history write exceeds 1024 messages or 16 MiB of payload")]
    BatchTooLarge,
    #[error("history requires a persistent database path")]
    NonPersistentPath,
}

/// SQLite storage for acknowledged events, intended for trusted application code.
/// Use a database in the application's private storage. Payloads are stored as
/// plaintext. Access to the history store and its database grants access to all
/// addresses in that database.
pub struct SqliteHistory {
    db: Connection,
}

impl SqliteHistory {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SqliteHistoryError> {
        let path = path.as_ref();
        if path.as_os_str().is_empty() || path == Path::new(":memory:") {
            return Err(SqliteHistoryError::NonPersistentPath);
        }
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_millis(500))?;
        db.set_limit(Limit::SQLITE_LIMIT_LENGTH, MAX_SQLITE_ROW_BYTES)?;
        db.pragma_update(None, "trusted_schema", false)?;
        db.pragma_update(None, "synchronous", "FULL")?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_inbox_history (
                 sequence INTEGER PRIMARY KEY,
                 session_id TEXT NOT NULL,
                 agent_id TEXT NOT NULL,
                 message_id BLOB NOT NULL UNIQUE,
                 kind TEXT NOT NULL,
                 call_uid BLOB,
                 provider_id TEXT,
                 status TEXT,
                 payload TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS agent_inbox_history_address
             ON agent_inbox_history(session_id, agent_id, sequence);",
        )?;
        db.prepare(INSERT_MESSAGE)?;
        Ok(Self { db })
    }

    /// Reads up to 256 rows and 16 MiB of payload for one address. Use zero to
    /// start and then use the last entry's sequence for the next page. Continue
    /// until a page is empty, as the byte budget can produce a short page.
    pub fn read_after(
        &self,
        address: &AgentAddress,
        after: i64,
        limit: u32,
    ) -> Result<Vec<HistoryEntry>, SqliteHistoryError> {
        let mut select = self.db.prepare(
            "SELECT sequence, message_id, kind, call_uid, provider_id, status, payload
             FROM agent_inbox_history
             WHERE session_id = ?1 AND agent_id = ?2 AND sequence > ?3
             ORDER BY sequence LIMIT ?4",
        )?;
        let mut rows = select.query(params![
            address.session_id(),
            address.agent_id(),
            after,
            limit.min(MAX_READ_ROWS)
        ])?;
        let mut entries = Vec::new();
        let mut remaining = MAX_PAYLOAD_BYTES;
        while let Some(row) = rows.next()? {
            let sequence = row.get(0)?;
            let payload = text_column(row, 6, sequence)?
                .ok_or(SqliteHistoryError::InvalidRecord(sequence))?;
            if payload.len() > MAX_PAYLOAD_BYTES {
                return Err(SqliteHistoryError::InvalidRecord(sequence));
            }
            if payload.len() > remaining {
                break;
            }
            remaining -= payload.len();
            entries.push(decode(row, sequence, payload)?);
        }
        Ok(entries)
    }
}

impl HistoryStore for SqliteHistory {
    type Error = SqliteHistoryError;

    fn commit(
        &mut self,
        address: &AgentAddress,
        messages: &[HistoryMessage],
    ) -> Result<(), Self::Error> {
        if messages.len() > MAX_MESSAGES {
            return Err(SqliteHistoryError::BatchTooLarge);
        }
        let mut remaining = MAX_PAYLOAD_BYTES;
        for message in messages {
            remaining = remaining
                .checked_sub(message.payload.len())
                .ok_or(SqliteHistoryError::BatchTooLarge)?;
            if let (_, Some(call), _) = encode(&message.kind) {
                validate_identifier(&call.provider_id)
                    .map_err(|_| SqliteHistoryError::InvalidMessage(message.id))?;
            }
        }
        let tx = self.db.transaction()?;
        {
            let mut insert = tx.prepare(INSERT_MESSAGE)?;
            for message in messages {
                let (kind, call, status) = encode(&message.kind);
                let values = params![
                    address.session_id(),
                    address.agent_id(),
                    message.id,
                    kind,
                    call.map(|id| id.uid),
                    call.map(|id| id.provider_id.as_ref()),
                    status,
                    message.payload.as_ref(),
                ];
                if insert.execute(values)? == 0 {
                    let same_message: bool = tx.query_row(
                        "SELECT EXISTS (
                             SELECT 1 FROM agent_inbox_history WHERE session_id = ?1
                             AND agent_id = ?2 AND message_id = ?3 AND kind = ?4
                             AND call_uid IS ?5 AND provider_id IS ?6 AND status IS ?7 AND payload = ?8
                         )",
                        values,
                        |row| row.get(0),
                    )?;
                    if !same_message {
                        return Err(SqliteHistoryError::ConflictingMessage(message.id));
                    }
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
}

fn encode(kind: &MessageKind) -> (&'static str, Option<&ToolCallId>, Option<&'static str>) {
    match kind {
        MessageKind::UserInput => ("user", None, None),
        MessageKind::ToolReply { call, status } => {
            let status = match status {
                ReplyStatus::Dispatched => "dispatched",
                ReplyStatus::DispatchFailed => "dispatch_failed",
                ReplyStatus::Rejected(ToolRejection::UnknownTool) => "unknown_tool",
                ReplyStatus::Rejected(ToolRejection::ApprovalDenied) => "approval_denied",
                ReplyStatus::Rejected(ToolRejection::ApprovalUnavailable) => "approval_unavailable",
                ReplyStatus::Completed(outcome) => encode_outcome(*outcome),
            };
            ("reply", Some(call), Some(status))
        }
        MessageKind::BackgroundResult { call, outcome } => {
            ("background", Some(call), Some(encode_outcome(*outcome)))
        }
    }
}

fn text_column<'row>(
    row: &'row Row<'_>,
    column: usize,
    sequence: i64,
) -> Result<Option<&'row str>, SqliteHistoryError> {
    match row.get_ref(column)? {
        ValueRef::Null => Ok(None),
        ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .map(Some)
            .map_err(|_| SqliteHistoryError::InvalidRecord(sequence)),
        _ => Err(SqliteHistoryError::InvalidRecord(sequence)),
    }
}

fn decode(row: &Row<'_>, sequence: i64, payload: &str) -> Result<HistoryEntry, SqliteHistoryError> {
    let invalid = || SqliteHistoryError::InvalidRecord(sequence);
    let kind = text_column(row, 2, sequence)?;
    let uid: Option<Uuid> = row.get(3)?;
    let provider_id = text_column(row, 4, sequence)?;
    if let Some(id) = provider_id {
        validate_identifier(id).map_err(|_| invalid())?;
    }
    let status = text_column(row, 5, sequence)?;
    let kind = match (kind, uid, provider_id, status) {
        (Some("user"), None, None, None) => MessageKind::UserInput,
        (Some("reply"), Some(uid), Some(provider_id), Some(status)) => {
            let status = match status {
                "dispatched" => ReplyStatus::Dispatched,
                "dispatch_failed" => ReplyStatus::DispatchFailed,
                "unknown_tool" => ReplyStatus::Rejected(ToolRejection::UnknownTool),
                "approval_denied" => ReplyStatus::Rejected(ToolRejection::ApprovalDenied),
                "approval_unavailable" => ReplyStatus::Rejected(ToolRejection::ApprovalUnavailable),
                status => ReplyStatus::Completed(decode_outcome(status).ok_or_else(invalid)?),
            };
            MessageKind::ToolReply {
                call: ToolCallId {
                    uid,
                    provider_id: provider_id.into(),
                },
                status,
            }
        }
        (Some("background"), Some(uid), Some(provider_id), Some(outcome)) => {
            MessageKind::BackgroundResult {
                call: ToolCallId {
                    uid,
                    provider_id: provider_id.into(),
                },
                outcome: decode_outcome(outcome).ok_or_else(invalid)?,
            }
        }
        _ => return Err(invalid()),
    };
    Ok(HistoryEntry {
        sequence,
        message: HistoryMessage {
            id: row.get(1)?,
            kind,
            payload: payload.into(),
        },
    })
}

fn encode_outcome(outcome: ToolOutcome) -> &'static str {
    match outcome {
        ToolOutcome::Succeeded => "succeeded",
        ToolOutcome::Failed => "failed",
        ToolOutcome::Cancelled => "cancelled",
        ToolOutcome::TimedOut => "timed_out",
    }
}

fn decode_outcome(status: &str) -> Option<ToolOutcome> {
    Some(match status {
        "succeeded" => ToolOutcome::Succeeded,
        "failed" => ToolOutcome::Failed,
        "cancelled" => ToolOutcome::Cancelled,
        "timed_out" => ToolOutcome::TimedOut,
        _ => return None,
    })
}

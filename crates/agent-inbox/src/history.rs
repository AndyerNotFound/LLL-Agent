use std::path::Path;

use rusqlite::{Connection, OpenFlags, Row, params};
use thiserror::Error;
use uuid::Uuid;

use crate::{AgentAddress, HistoryMessage, MessageKind, ReplyStatus, ToolCallId, ToolOutcome};

pub trait HistoryStore {
    type Error;

    /// Commits the entire selection in the given order as one durable transaction.
    /// Retrying the same message IDs and contents must succeed without appending
    /// duplicates. Reusing an ID for different contents or another agent must fail.
    fn commit(&mut self, address: &AgentAddress, messages: &[HistoryMessage]) -> Result<(), Self::Error>;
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
}

/// SQLite storage for acknowledged events. Open a connection on each worker
/// that needs one and pass a filesystem path owned by the application.
pub struct SqliteHistory {
    db: Connection,
}

impl SqliteHistory {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SqliteHistoryError> {
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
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
        Ok(Self { db })
    }

    /// Reads committed history for one address. Use zero to start and then use
    /// the last entry's sequence for the next page.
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
        let mut rows = select.query(params![address.session_id(), address.agent_id(), after, limit])?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next()? {
            entries.push(decode(row)?);
        }
        Ok(entries)
    }
}

impl HistoryStore for SqliteHistory {
    type Error = SqliteHistoryError;

    fn commit(&mut self, address: &AgentAddress, messages: &[HistoryMessage]) -> Result<(), Self::Error> {
        let tx = self.db.transaction()?;
        {
            let mut insert = tx.prepare(
                "INSERT INTO agent_inbox_history
                 (session_id, agent_id, message_id, kind, call_uid, provider_id, status, payload)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(message_id) DO NOTHING",
            )?;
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
                ReplyStatus::Completed(outcome) => encode_outcome(*outcome),
            };
            ("reply", Some(call), Some(status))
        }
        MessageKind::BackgroundResult { call, outcome } => {
            ("background", Some(call), Some(encode_outcome(*outcome)))
        }
    }
}

fn decode(row: &Row<'_>) -> Result<HistoryEntry, SqliteHistoryError> {
    let sequence = row.get(0)?;
    let invalid = || SqliteHistoryError::InvalidRecord(sequence);
    let kind: String = row.get(2)?;
    let uid: Option<Uuid> = row.get(3)?;
    let provider_id: Option<String> = row.get(4)?;
    let status: Option<String> = row.get(5)?;
    let kind = match (kind.as_str(), uid, provider_id, status.as_deref()) {
        ("user", None, None, None) => MessageKind::UserInput,
        ("reply", Some(uid), Some(provider_id), Some(status)) => {
            let status = match status {
                "dispatched" => ReplyStatus::Dispatched,
                "dispatch_failed" => ReplyStatus::DispatchFailed,
                status => ReplyStatus::Completed(decode_outcome(status).ok_or_else(invalid)?),
            };
            MessageKind::ToolReply { call: ToolCallId { uid, provider_id: provider_id.into() }, status }
        }
        ("background", Some(uid), Some(provider_id), Some(outcome)) => {
            MessageKind::BackgroundResult {
                call: ToolCallId { uid, provider_id: provider_id.into() },
                outcome: decode_outcome(outcome).ok_or_else(invalid)?,
            }
        }
        _ => return Err(invalid()),
    };
    Ok(HistoryEntry {
        sequence,
        message: HistoryMessage { id: row.get(1)?, kind, payload: row.get::<_, String>(6)?.into_boxed_str() },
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

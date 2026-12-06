use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    Background,
    SubAgent,
}

impl TaskKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::SubAgent => "sub_agent",
        }
    }
}

/// Routing shape of a background task.
///
/// `Poll` keeps a single replaceable progress snapshot that the parent pulls with
/// `query_task`; `Linear` pushes every state change to the parent status feed. Both
/// publish an ordinary inbox message once they reach a terminal state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskMode {
    Poll,
    Linear,
}

impl TaskMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Poll => "poll",
            Self::Linear => "linear",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl TaskState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskRecord {
    pub uid: String,
    /// Monotonic admission order. Used for stable listing; never exposed as identity.
    pub seq: u64,
    pub kind: TaskKind,
    pub mode: TaskMode,
    pub session_id: String,
    pub parent_agent_id: String,
    pub label: String,
    /// Foreground delegated runs are queryable but do not duplicate their inline result.
    #[serde(default = "notify_parent_default")]
    pub notify_parent: bool,
    /// Stable sub-agent conversation owning this execution, when present.
    #[serde(default)]
    pub agent_uid: Option<String>,
    /// Deterministic key derived from the originating tool call. Two dispatches that
    /// normalize to the same key resolve to the same *unfinished* task instead of running
    /// the work twice.
    pub idempotency_key: String,
    pub state: TaskState,
    pub result: String,
    pub error: Option<String>,
    pub revision: u64,
    pub created_at_millis: u128,
    pub updated_at_millis: u128,
    pub notes: Vec<String>,
}

impl TaskRecord {
    pub fn is_done(&self) -> bool {
        self.state.is_terminal()
    }

    pub fn set_state(&mut self, state: TaskState) {
        if !self.is_done() {
            self.state = state;
            self.touch();
        }
    }

    pub fn set_result(&mut self, result: impl Into<String>) {
        if !self.is_done() {
            self.result = result.into();
            self.touch();
        }
    }

    pub fn note(&mut self, note: impl Into<String>) {
        if self.is_done() {
            return;
        }
        self.notes.push(note.into());
        if self.notes.len() > 200 {
            self.notes.remove(0);
        }
        self.touch();
    }

    pub fn complete(&mut self, result: impl Into<String>) {
        if self.is_done() {
            return;
        }
        self.result = result.into();
        self.error = None;
        self.state = TaskState::Completed;
        self.touch();
    }

    pub fn fail(&mut self, error: impl Into<String>) {
        if self.is_done() {
            return;
        }
        self.error = Some(error.into());
        self.state = TaskState::Failed;
        self.touch();
    }

    pub fn cancel(&mut self, reason: impl Into<String>) {
        if self.is_done() {
            return;
        }
        self.error = Some(reason.into());
        self.state = TaskState::Cancelled;
        self.touch();
    }

    fn touch(&mut self) {
        self.revision = self.revision.saturating_add(1);
        self.updated_at_millis = now_millis();
    }
}

#[derive(Clone)]
pub struct TaskStore {
    inner: Arc<Mutex<HashMap<String, TaskRecord>>>,
    seq: Arc<AtomicU64>,
}

impl Default for TaskStore {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskStore {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            seq: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Opaque task identity. Hosts must treat it as an uninterpreted handle.
    pub fn next_uid(&self, prefix: &str) -> String {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        uid_for(prefix, seq)
    }

    pub fn create(
        &self,
        kind: TaskKind,
        mode: TaskMode,
        session_id: impl Into<String>,
        parent_agent_id: impl Into<String>,
        label: impl Into<String>,
    ) -> TaskRecord {
        self.create_with_key(
            kind,
            mode,
            session_id,
            parent_agent_id,
            label,
            String::new(),
        )
        .0
    }

    /// Insert a task, or return the existing one when `idempotency_key` already matches an
    /// unfinished task in the same session and parent agent.
    ///
    /// The boolean reports whether a new record was created. A finished task never blocks a
    /// new dispatch: its result has already been delivered, so repeating the call starts
    /// fresh work.
    pub fn create_with_key(
        &self,
        kind: TaskKind,
        mode: TaskMode,
        session_id: impl Into<String>,
        parent_agent_id: impl Into<String>,
        label: impl Into<String>,
        idempotency_key: impl Into<String>,
    ) -> (TaskRecord, bool) {
        let session_id: String = session_id.into();
        let parent_agent_id: String = parent_agent_id.into();
        let label: String = label.into();
        let idempotency_key: String = idempotency_key.into();
        let mut records = self.inner.lock().expect("task store poisoned");
        if !idempotency_key.is_empty() {
            let existing = records.values().find(|record| {
                record.session_id == session_id
                    && record.parent_agent_id == parent_agent_id
                    && record.idempotency_key == idempotency_key
                    && !record.is_done()
            });
            if let Some(existing) = existing {
                return (existing.clone(), false);
            }
        }
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let now = now_millis();
        let record = TaskRecord {
            uid: uid_for(
                match kind {
                    TaskKind::Background => "bg",
                    TaskKind::SubAgent => "sub",
                },
                seq,
            ),
            seq,
            kind,
            mode,
            session_id,
            parent_agent_id,
            label,
            notify_parent: true,
            agent_uid: None,
            idempotency_key,
            state: TaskState::Queued,
            result: String::new(),
            error: None,
            revision: 0,
            created_at_millis: now,
            updated_at_millis: now,
            notes: Vec::new(),
        };
        records.insert(record.uid.clone(), record.clone());
        (record, true)
    }

    pub fn get(&self, uid: &str) -> Option<TaskRecord> {
        self.inner
            .lock()
            .expect("task store poisoned")
            .get(uid)
            .cloned()
    }

    pub fn find_by_key(
        &self,
        session_id: &str,
        parent_agent_id: &str,
        idempotency_key: &str,
    ) -> Option<TaskRecord> {
        if idempotency_key.is_empty() {
            return None;
        }
        self.inner
            .lock()
            .expect("task store poisoned")
            .values()
            .find(|record| {
                record.session_id == session_id
                    && record.parent_agent_id == parent_agent_id
                    && record.idempotency_key == idempotency_key
                    && !record.is_done()
            })
            .cloned()
    }

    pub fn update<F, R>(&self, uid: &str, update: F) -> Option<R>
    where
        F: FnOnce(&mut TaskRecord) -> R,
    {
        let mut records = self.inner.lock().expect("task store poisoned");
        records.get_mut(uid).map(update)
    }

    pub fn of_session(&self, session_id: &str) -> Vec<TaskRecord> {
        let mut records: Vec<TaskRecord> = self
            .inner
            .lock()
            .expect("task store poisoned")
            .values()
            .filter(|record| record.session_id == session_id)
            .cloned()
            .collect();
        sort_by_seq(&mut records);
        records
    }

    pub fn other_sessions(&self, session_id: &str) -> Vec<TaskRecord> {
        let mut records: Vec<TaskRecord> = self
            .inner
            .lock()
            .expect("task store poisoned")
            .values()
            .filter(|record| record.session_id != session_id)
            .cloned()
            .collect();
        sort_by_seq(&mut records);
        records
    }

    pub fn unfinished(&self, session_id: &str) -> Vec<TaskRecord> {
        let mut records: Vec<TaskRecord> = self
            .inner
            .lock()
            .expect("task store poisoned")
            .values()
            .filter(|record| record.session_id == session_id && !record.is_done())
            .cloned()
            .collect();
        sort_by_seq(&mut records);
        records
    }

    pub fn len(&self) -> usize {
        self.inner.lock().expect("task store poisoned").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn notify_parent_default() -> bool {
    true
}

fn uid_for(prefix: &str, seq: u64) -> String {
    format!("{prefix}-{:x}-{seq:x}", now_millis())
}

/// Deterministic ordering keeps query output stable across runs.
fn sort_by_seq(records: &mut [TaskRecord]) {
    records.sort_by_key(|record| record.seq);
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with_task() -> (TaskStore, TaskRecord) {
        let store = TaskStore::new();
        let record = store.create(
            TaskKind::Background,
            TaskMode::Poll,
            "session",
            "parent",
            "job",
        );
        (store, record)
    }

    #[test]
    fn duplicate_idempotency_key_resolves_to_the_same_task() {
        let store = TaskStore::new();
        let (first, created_first) = store.create_with_key(
            TaskKind::Background,
            TaskMode::Poll,
            "session",
            "parent",
            "job",
            "key-1",
        );
        let (second, created_second) = store.create_with_key(
            TaskKind::Background,
            TaskMode::Poll,
            "session",
            "parent",
            "job",
            "key-1",
        );
        assert!(created_first);
        assert!(!created_second);
        assert_eq!(first.uid, second.uid);
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn finished_task_does_not_block_a_new_dispatch() {
        let store = TaskStore::new();
        let (first, _) = store.create_with_key(
            TaskKind::Background,
            TaskMode::Poll,
            "session",
            "parent",
            "job",
            "key-1",
        );
        assert!(store
            .update(&first.uid, |task| task.complete("done"))
            .is_some());
        let (second, created) = store.create_with_key(
            TaskKind::Background,
            TaskMode::Poll,
            "session",
            "parent",
            "job",
            "key-1",
        );
        assert!(created);
        assert_ne!(first.uid, second.uid);
        assert_eq!(store.len(), 2);
    }

    #[test]
    fn idempotency_key_is_scoped_to_session_and_parent() {
        let store = TaskStore::new();
        store.create_with_key(TaskKind::Background, TaskMode::Poll, "a", "p", "job", "k");
        store.create_with_key(TaskKind::Background, TaskMode::Poll, "b", "p", "job", "k");
        assert_eq!(store.len(), 2);
    }

    #[test]
    fn empty_idempotency_key_always_creates_a_new_task() {
        let store = TaskStore::new();
        store.create(TaskKind::Background, TaskMode::Poll, "s", "p", "job");
        store.create(TaskKind::Background, TaskMode::Poll, "s", "p", "job");
        assert_eq!(store.len(), 2);
    }

    #[test]
    fn terminal_states_are_immutable() {
        let (store, record) = store_with_task();
        assert!(store
            .update(&record.uid, |task| task.complete("done"))
            .is_some());
        assert!(store
            .update(&record.uid, |task| task.fail("late failure"))
            .is_some());
        let stored = store.get(&record.uid).unwrap();
        assert_eq!(stored.state, TaskState::Completed);
        assert!(stored.error.is_none());
    }

    #[test]
    fn notes_are_bounded() {
        let (store, record) = store_with_task();
        for index in 0..250 {
            assert!(store
                .update(&record.uid, |task| task.note(format!("n{index}")))
                .is_some());
        }
        let stored = store.get(&record.uid).unwrap();
        assert_eq!(stored.notes.len(), 200);
        assert_eq!(stored.notes.last().unwrap(), "n249");
    }

    #[test]
    fn session_listing_is_sorted_by_admission() {
        let store = TaskStore::new();
        for label in ["a", "b", "c"] {
            store.create(TaskKind::Background, TaskMode::Poll, "s", "p", label);
        }
        let labels: Vec<String> = store
            .of_session("s")
            .into_iter()
            .map(|record| record.label)
            .collect();
        assert_eq!(labels, vec!["a", "b", "c"]);
    }

    #[test]
    fn unfinished_listing_excludes_terminal_tasks() {
        let store = TaskStore::new();
        let running = store.create(TaskKind::Background, TaskMode::Poll, "s", "p", "running");
        let done = store.create(TaskKind::Background, TaskMode::Poll, "s", "p", "done");
        assert!(store
            .update(&done.uid, |task| task.complete("ok"))
            .is_some());
        let unfinished: Vec<String> = store
            .unfinished("s")
            .into_iter()
            .map(|record| record.uid)
            .collect();
        assert_eq!(unfinished, vec![running.uid]);
    }
}

mod feedback;

pub(crate) use self::feedback::{
    AttemptBlocked, AttemptVerdict, FeedbackRun, PriorityInbox, RunningTool, ToolBlocked,
};

use crate::feedback::{FeedbackEvent, FeedbackId};
use crate::model::Usage;
use crate::task::{TaskKind, TaskMode, TaskRecord, TaskState};
use crate::task_list::{TaskListNoteKind, TaskListNotice};
use crate::tool::CancellationToken;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

/// Replaceable view of a background task, keyed by task UID.
///
/// Only `Poll` tasks maintain a snapshot: each progress update overwrites the previous
/// one, so the parent always reads the newest state and no intermediate result is ever
/// queued as a message.
#[derive(Clone, Debug)]
pub struct TaskSnapshot {
    pub uid: String,
    pub session_id: String,
    pub parent_agent_id: String,
    pub kind: TaskKind,
    pub mode: TaskMode,
    pub state: TaskState,
    pub revision: u64,
    pub result: String,
    pub error: Option<String>,
    pub label: String,
}

impl From<&TaskRecord> for TaskSnapshot {
    fn from(record: &TaskRecord) -> Self {
        Self {
            uid: record.uid.clone(),
            session_id: record.session_id.clone(),
            parent_agent_id: record.parent_agent_id.clone(),
            kind: record.kind,
            mode: record.mode,
            state: record.state,
            revision: record.revision,
            result: record.result.clone(),
            error: record.error.clone(),
            label: record.label.clone(),
        }
    }
}

impl TaskSnapshot {
    /// True when the snapshot belongs to the given session and was dispatched by the
    /// given parent agent. Every read path is scoped this way.
    pub fn belongs_to(&self, session_id: &str, parent_agent_id: &str) -> bool {
        self.session_id == session_id && self.parent_agent_id == parent_agent_id
    }
}

/// One pushed progress update from a `Linear` task.
///
/// Linear tasks report state changes eagerly instead of waiting to be queried, so the
/// parent loop sees movement while the work is still running.
#[derive(Clone, Debug)]
pub struct TaskStatusUpdate {
    pub uid: String,
    pub session_id: String,
    pub agent_id: String,
    pub state: TaskState,
    pub revision: u64,
    pub note: Option<String>,
    pub result: String,
    pub error: Option<String>,
}

/// An ordinary inbox message. Background tasks contribute a minimal terminal notice,
/// while completed sub-agents deliver their result through this type.
#[derive(Clone, Debug)]
pub struct InboxMessage {
    /// Stable sub-agent identity, absent for ordinary background tasks.
    pub agent_uid: Option<String>,
    pub uid: String,
    pub session_id: String,
    pub agent_id: String,
    pub status: TaskState,
    pub content: String,
}

/// What a foreground agent produced at one point in a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakeKind {
    /// Assistant text accepted into the transcript.
    Speech,
    /// One rendered tool result.
    ToolResult,
    /// The run stopped, whether it completed or not.
    Terminal,
}

impl TakeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Speech => "speech",
            Self::ToolResult => "tool_result",
            Self::Terminal => "terminal",
        }
    }
}

/// How a foreground run ended, mirrored from `RunStatus` without coupling the
/// inbox to the agent-loop type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakeOutcome {
    Completed,
    StepLimit,
    Aborted,
    Error,
}

impl TakeOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::StepLimit => "step_limit",
            Self::Aborted => "aborted",
            Self::Error => "error",
        }
    }
}

/// One unit of foreground output harvested by the host.
///
/// Takes are deliberately separate from [`InboxMessage`]: task traffic is fed
/// back into the model as system messages, while takes are only ever read by the
/// host. A take is addressed to the agent that produced it, so several agents in
/// one session can be consumed independently.
#[derive(Clone, Debug)]
pub struct Take {
    /// Inbox-assigned, monotonic within this runtime.
    pub uid: String,
    pub session_id: String,
    pub agent_id: String,
    /// Foreground turn number, starting at one.
    pub turn: u64,
    pub kind: TakeKind,
    pub text: String,
    /// Set on [`TakeKind::ToolResult`].
    pub tool: Option<String>,
    /// Set on [`TakeKind::ToolResult`].
    pub call_id: Option<String>,
    /// Set on [`TakeKind::ToolResult`]: the call's request body. Complete, or a
    /// bounded partial view when the serving provider withholds tool details.
    pub arguments: Option<String>,
    /// Token accounting for the assistant turn; zero for other kinds.
    pub usage: Usage,
    /// Set on [`TakeKind::Terminal`].
    pub outcome: Option<TakeOutcome>,
}

/// Upper bound on undrained takes per address. The oldest take is dropped first so
/// a host that stops draining cannot grow a long-lived runtime without bound.
const TAKE_LIMIT_PER_AGENT: usize = 256;

/// Upper bound on queued low-priority task-list notes per inbox. Reminders replace
/// each other, and completion notices coalesce, so this is only a safety net.
const TASK_NOTE_LIMIT: usize = 8;

/// One foreground tool result published to the host.
///
/// The text and request body follow the serving provider's
/// `return_tool_call_details` policy: a provider that withholds details keeps a
/// failure in full but replaces successful output with an acknowledgement, and
/// sends a bounded partial body instead of the complete arguments.
#[derive(Clone, Debug)]
pub struct ToolTake {
    /// Foreground turn number, starting at one.
    pub turn: u64,
    pub tool: String,
    pub call_id: String,
    pub text: String,
    /// The call's request body, complete or partial as described above.
    pub arguments: Option<String>,
}

/// Parent-owned mailbox with separate feedback and background task channels:
///
/// * `priority` — released observations, reserved before ordinary model inputs.
/// * `latest` — replaceable snapshot per task UID (`Poll` tasks).
/// * `status` — ordered push feed of in-flight updates (`Linear` tasks).
/// * `terminal` — ordinary messages, queued exactly once per task UID.
///
/// Status and terminal entries are drained at loop boundaries; snapshots are pulled on
/// demand and are never consumed.
#[derive(Clone, Default)]
pub struct Inbox {
    inner: Arc<Mutex<InboxState>>,
    pub(crate) priority: PriorityInbox,
}

#[derive(Default)]
struct InboxState {
    latest: HashMap<String, TaskSnapshot>,
    status: VecDeque<TaskStatusUpdate>,
    status_revisions: HashMap<String, u64>,
    status_per_task: HashMap<String, usize>,
    terminal: VecDeque<InboxMessage>,
    terminal_uids: HashMap<String, ()>,
    task_notes: VecDeque<TaskListNotice>,
    takes: VecDeque<Take>,
    next_take: u64,
}

impl Inbox {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inspect released feedback awaiting consumption by this address, in delivery order.
    pub fn pending_feedback_for(&self, session_id: &str, agent_id: &str) -> Vec<FeedbackEvent> {
        self.priority.pending(session_id, agent_id)
    }

    /// Discard a released observation when no model request is reserving this address.
    /// This lets the host recover from an observation larger than the configured budget.
    pub fn discard_feedback_for(&self, session_id: &str, agent_id: &str, id: FeedbackId) -> bool {
        self.priority.discard(session_id, agent_id, id)
    }

    pub(crate) fn tool_blocked(
        &self,
        session_id: &str,
        agent_id: &str,
        cancellation: &CancellationToken,
    ) -> Option<ToolBlocked> {
        self.priority
            .tool_blocked(session_id, agent_id, cancellation)
    }

    pub(crate) fn has_running_tools(&self, session_id: &str, agent_id: &str) -> bool {
        self.priority.has_running_tools(session_id, agent_id)
    }

    pub(crate) fn admit_tool(
        &self,
        session_id: &str,
        agent_id: &str,
        cancellation: &CancellationToken,
    ) -> Result<RunningTool, ToolBlocked> {
        self.priority.admit_tool(session_id, agent_id, cancellation)
    }

    pub(crate) fn start_feedback_run(
        &self,
        session_id: &str,
        agent_id: &str,
    ) -> Option<FeedbackRun> {
        self.priority.start_run(session_id, agent_id)
    }

    /// Overwrite the pull snapshot for a task. Stale revisions are ignored so an
    /// out-of-order update can never roll the snapshot backwards.
    pub fn publish_snapshot(&self, snapshot: TaskSnapshot) -> bool {
        let mut state = self.inner.lock().expect("inbox poisoned");
        let replace = match state.latest.get(&snapshot.uid) {
            Some(current) => snapshot.revision >= current.revision,
            None => true,
        };
        if replace {
            state.latest.insert(snapshot.uid.clone(), snapshot);
        }
        replace
    }

    pub fn latest(&self, uid: &str) -> Option<TaskSnapshot> {
        self.inner
            .lock()
            .expect("inbox poisoned")
            .latest
            .get(uid)
            .cloned()
    }

    pub fn latest_for(
        &self,
        uid: &str,
        session_id: &str,
        parent_agent_id: &str,
    ) -> Option<TaskSnapshot> {
        self.latest(uid)
            .filter(|snapshot| snapshot.belongs_to(session_id, parent_agent_id))
    }

    /// Push an in-flight update for a `Linear` task.
    ///
    /// Returns `false` for terminal updates (those belong on the ordinary message
    /// channel), for stale revisions, and for updates dropped by the per-task cap.
    pub fn publish_status(&self, update: TaskStatusUpdate, per_task_limit: usize) -> bool {
        if update.state.is_terminal() {
            return false;
        }
        let mut state = self.inner.lock().expect("inbox poisoned");
        // Once a task is terminal, late progress from a racing worker must not reappear.
        if state.terminal_uids.contains_key(&update.uid) {
            return false;
        }
        if state
            .status_revisions
            .get(&update.uid)
            .is_some_and(|seen| update.revision <= *seen)
        {
            return false;
        }
        let limit = per_task_limit.max(1);
        let pending = state.status_per_task.get(&update.uid).copied().unwrap_or(0);
        if pending >= limit {
            // Drop the oldest update of this task so the newest progress always fits.
            if let Some(position) = state
                .status
                .iter()
                .position(|queued| queued.uid == update.uid)
            {
                state.status.remove(position);
                state
                    .status_per_task
                    .insert(update.uid.clone(), pending.saturating_sub(1));
            }
        }
        state
            .status_revisions
            .insert(update.uid.clone(), update.revision);
        *state.status_per_task.entry(update.uid.clone()).or_insert(0) += 1;
        state.status.push_back(update);
        true
    }

    /// Queue a terminal notice for a background task or the result of a completed sub-agent.
    ///
    /// Idempotent per UID: the same task can never enqueue two completion messages.
    /// Pending status updates for the task are dropped because the completion notice
    /// already supersedes them.
    pub fn publish_terminal(&self, snapshot: TaskSnapshot) -> bool {
        self.publish_terminal_for_agent(snapshot, None)
    }

    pub(crate) fn publish_terminal_for_agent(
        &self,
        snapshot: TaskSnapshot,
        agent_uid: Option<&str>,
    ) -> bool {
        if !snapshot.state.is_terminal() {
            return false;
        }
        let mut state = self.inner.lock().expect("inbox poisoned");
        if snapshot.mode == TaskMode::Poll {
            let replace = match state.latest.get(&snapshot.uid) {
                Some(current) => snapshot.revision >= current.revision,
                None => true,
            };
            if replace {
                state.latest.insert(snapshot.uid.clone(), snapshot.clone());
            }
        }
        // Failed and canceled sub-agents remain queryable through their task records,
        // but only successful completion is a returnable answer in the parent's inbox.
        if snapshot.kind == TaskKind::SubAgent && snapshot.state != TaskState::Completed {
            return false;
        }
        if state
            .terminal_uids
            .insert(snapshot.uid.clone(), ())
            .is_some()
        {
            return false;
        }
        state.status.retain(|queued| queued.uid != snapshot.uid);
        state.status_per_task.remove(&snapshot.uid);
        state.status_revisions.remove(&snapshot.uid);
        let parent_agent_id = snapshot.parent_agent_id.clone();
        let content = terminal_content(&snapshot, agent_uid);
        if let (TaskKind::SubAgent, Some(agent_uid)) = (snapshot.kind, agent_uid) {
            if let Some(existing) = state.terminal.iter_mut().find(|message| {
                message.session_id == snapshot.session_id
                    && message.agent_id == parent_agent_id
                    && message.agent_uid.as_deref() == Some(agent_uid)
            }) {
                // Coalesce only a result that is still waiting in the inbox. A
                // message already collected by the parent is not rewritten.
                existing.uid = snapshot.uid;
                existing.status = snapshot.state;
                existing.content = content;
                return true;
            }
        }
        state.terminal.push_back(InboxMessage {
            agent_uid: agent_uid.map(str::to_owned),
            uid: snapshot.uid,
            session_id: snapshot.session_id,
            agent_id: parent_agent_id,
            status: snapshot.state,
            content,
        });
        true
    }

    /// Consume every queued ordinary message.
    pub fn drain_messages(&self) -> Vec<InboxMessage> {
        self.inner
            .lock()
            .expect("inbox poisoned")
            .terminal
            .drain(..)
            .collect()
    }

    /// Consume only the ordinary messages addressed to one parent agent.
    ///
    /// Messages for other agents stay queued: a sub-agent that exits before collecting
    /// its mail must not swallow another agent's delivery.
    pub fn drain_messages_for(&self, session_id: &str, parent_agent_id: &str) -> Vec<InboxMessage> {
        let mut state = self.inner.lock().expect("inbox poisoned");
        let mut delivered = Vec::new();
        let mut pending = VecDeque::new();
        while let Some(message) = state.terminal.pop_front() {
            if message.session_id == session_id && message.agent_id == parent_agent_id {
                delivered.push(message);
            } else {
                pending.push_back(message);
            }
        }
        state.terminal = pending;
        delivered
    }

    /// Queue a low-priority task-list reminder or automatic-completion notice.
    ///
    /// A reminder replaces an older undelivered reminder for the same conversation
    /// generation; only the newest schedule matters. Automatic-completion notices are
    /// coalesced so a batch of completions does not produce a burst of system messages.
    pub fn publish_task_note(&self, notice: TaskListNotice) -> bool {
        let mut state = self.inner.lock().expect("inbox poisoned");
        match notice.kind {
            TaskListNoteKind::Reminder => {
                state.task_notes.retain(|queued| {
                    !(queued.session_id == notice.session_id
                        && queued.agent_id == notice.agent_id
                        && queued.slot == notice.slot
                        && queued.generation == notice.generation
                        && queued.kind == TaskListNoteKind::Reminder)
                });
                state.task_notes.push_back(notice);
            }
            TaskListNoteKind::AutoCompleted => {
                if let Some(existing) = state.task_notes.iter_mut().rev().find(|queued| {
                    queued.session_id == notice.session_id
                        && queued.agent_id == notice.agent_id
                        && queued.slot == notice.slot
                        && queued.generation == notice.generation
                        && queued.kind == TaskListNoteKind::AutoCompleted
                }) {
                    existing.content.push('\n');
                    existing.content.push_str(&notice.content);
                    existing.revision = notice.revision;
                } else {
                    state.task_notes.push_back(notice);
                }
            }
        }
        while state.task_notes.len() > TASK_NOTE_LIMIT {
            state.task_notes.pop_front();
        }
        true
    }

    /// Consume only task-list notes addressed to one parent agent.
    pub fn drain_task_notes_for(
        &self,
        session_id: &str,
        parent_agent_id: &str,
    ) -> Vec<TaskListNotice> {
        let mut state = self.inner.lock().expect("inbox poisoned");
        let mut delivered = Vec::new();
        let mut pending = VecDeque::new();
        while let Some(note) = state.task_notes.pop_front() {
            if note.session_id == session_id && note.agent_id == parent_agent_id {
                delivered.push(note);
            } else {
                pending.push_back(note);
            }
        }
        state.task_notes = pending;
        delivered
    }

    /// Non-consuming view for hosts and tests.
    pub fn pending_task_notes_for(
        &self,
        session_id: &str,
        parent_agent_id: &str,
    ) -> Vec<TaskListNotice> {
        self.inner
            .lock()
            .expect("inbox poisoned")
            .task_notes
            .iter()
            .filter(|note| note.session_id == session_id && note.agent_id == parent_agent_id)
            .cloned()
            .collect()
    }

    pub fn pending_task_note_count(&self) -> usize {
        self.inner.lock().expect("inbox poisoned").task_notes.len()
    }

    /// Consume the pushed status updates addressed to one parent agent.
    pub fn drain_status_for(
        &self,
        session_id: &str,
        parent_agent_id: &str,
    ) -> Vec<TaskStatusUpdate> {
        let mut state = self.inner.lock().expect("inbox poisoned");
        let mut delivered = Vec::new();
        let mut pending = VecDeque::new();
        while let Some(update) = state.status.pop_front() {
            if update.session_id == session_id && update.agent_id == parent_agent_id {
                if let Some(count) = state.status_per_task.get_mut(&update.uid) {
                    *count = count.saturating_sub(1);
                }
                delivered.push(update);
            } else {
                pending.push_back(update);
            }
        }
        state.status = pending;
        state.status_per_task.retain(|_, count| *count > 0);
        delivered
    }

    /// Consume only the pushed status updates for one task addressed to one parent agent.
    ///
    /// `inspect` uses this so that reading a single task never discards the pending
    /// progress of other tasks.
    pub fn drain_status_for_task(
        &self,
        uid: &str,
        session_id: &str,
        parent_agent_id: &str,
    ) -> Vec<TaskStatusUpdate> {
        let mut state = self.inner.lock().expect("inbox poisoned");
        let mut delivered = Vec::new();
        let mut pending = VecDeque::new();
        while let Some(update) = state.status.pop_front() {
            let matches = update.uid == uid
                && update.session_id == session_id
                && update.agent_id == parent_agent_id;
            if matches {
                if let Some(count) = state.status_per_task.get_mut(&update.uid) {
                    *count = count.saturating_sub(1);
                }
                delivered.push(update);
            } else {
                pending.push_back(update);
            }
        }
        state.status = pending;
        state.status_per_task.retain(|_, count| *count > 0);
        delivered
    }

    pub fn pending_message_count(&self) -> usize {
        self.inner.lock().expect("inbox poisoned").terminal.len()
    }

    pub fn pending_status_count(&self) -> usize {
        self.inner.lock().expect("inbox poisoned").status.len()
    }

    /// How many in-flight updates for one task are still waiting for this parent.
    pub fn pending_status_for(&self, uid: &str, session_id: &str, parent_agent_id: &str) -> usize {
        self.inner
            .lock()
            .expect("inbox poisoned")
            .status
            .iter()
            .filter(|update| {
                update.uid == uid
                    && update.session_id == session_id
                    && update.agent_id == parent_agent_id
            })
            .count()
    }

    /// Non-consuming view of the ordinary messages waiting for one parent agent.
    ///
    /// Hosts use this to render a pending badge without stealing the delivery from the
    /// agent loop.
    pub fn pending_messages_for(
        &self,
        session_id: &str,
        parent_agent_id: &str,
    ) -> Vec<InboxMessage> {
        self.inner
            .lock()
            .expect("inbox poisoned")
            .terminal
            .iter()
            .filter(|message| {
                message.session_id == session_id && message.agent_id == parent_agent_id
            })
            .cloned()
            .collect()
    }

    /// Record assistant text accepted into the foreground transcript.
    pub fn publish_speech(
        &self,
        session_id: &str,
        agent_id: &str,
        turn: u64,
        text: impl Into<String>,
        usage: Usage,
    ) {
        self.push_take(Take {
            uid: String::new(),
            session_id: session_id.into(),
            agent_id: agent_id.into(),
            turn,
            kind: TakeKind::Speech,
            text: text.into(),
            tool: None,
            call_id: None,
            arguments: None,
            usage,
            outcome: None,
        });
    }

    /// Record one rendered tool result produced by the foreground agent.
    pub fn publish_tool_result(&self, session_id: &str, agent_id: &str, take: ToolTake) {
        self.push_take(Take {
            uid: String::new(),
            session_id: session_id.into(),
            agent_id: agent_id.into(),
            turn: take.turn,
            kind: TakeKind::ToolResult,
            text: take.text,
            tool: Some(take.tool),
            call_id: Some(take.call_id),
            arguments: take.arguments,
            usage: Usage::default(),
            outcome: None,
        });
    }

    /// Record the end of a foreground run.
    pub fn publish_run_end(
        &self,
        session_id: &str,
        agent_id: &str,
        turn: u64,
        outcome: TakeOutcome,
        text: impl Into<String>,
    ) {
        self.push_take(Take {
            uid: String::new(),
            session_id: session_id.into(),
            agent_id: agent_id.into(),
            turn,
            kind: TakeKind::Terminal,
            text: text.into(),
            tool: None,
            call_id: None,
            arguments: None,
            usage: Usage::default(),
            outcome: Some(outcome),
        });
    }

    fn push_take(&self, take: Take) {
        let mut state = self.inner.lock().expect("inbox poisoned");
        state.next_take = state.next_take.saturating_add(1);
        let uid = format!("take-{}", state.next_take);
        let same_address = |queued: &Take| {
            queued.session_id == take.session_id && queued.agent_id == take.agent_id
        };
        if state
            .takes
            .iter()
            .filter(|queued| same_address(queued))
            .count()
            >= TAKE_LIMIT_PER_AGENT
        {
            if let Some(index) = state.takes.iter().position(same_address) {
                let _ = state.takes.remove(index);
            }
        }
        state.takes.push_back(Take { uid, ..take });
    }

    /// Consume the takes produced by one foreground agent.
    pub fn drain_takes_for(&self, session_id: &str, agent_id: &str) -> Vec<Take> {
        let mut state = self.inner.lock().expect("inbox poisoned");
        let mut delivered = Vec::new();
        let mut pending = VecDeque::new();
        while let Some(take) = state.takes.pop_front() {
            if take.session_id == session_id && take.agent_id == agent_id {
                delivered.push(take);
            } else {
                pending.push_back(take);
            }
        }
        state.takes = pending;
        delivered
    }

    /// Non-consuming view of the takes waiting for one foreground agent.
    pub fn pending_takes_for(&self, session_id: &str, agent_id: &str) -> Vec<Take> {
        self.inner
            .lock()
            .expect("inbox poisoned")
            .takes
            .iter()
            .filter(|take| take.session_id == session_id && take.agent_id == agent_id)
            .cloned()
            .collect()
    }

    /// Drop every trace of a task. Used when a task record is reclaimed.
    pub fn forget(&self, uid: &str) {
        let mut state = self.inner.lock().expect("inbox poisoned");
        state.latest.remove(uid);
        state.status.retain(|queued| queued.uid != uid);
        state.status_per_task.remove(uid);
        state.status_revisions.remove(uid);
        state.terminal_uids.remove(uid);
        state.terminal.retain(|message| message.uid != uid);
    }
}

fn terminal_content(snapshot: &TaskSnapshot, agent_uid: Option<&str>) -> String {
    if snapshot.kind == TaskKind::Background {
        // System messages bypass ToolDetail::ErrorsOnly. Leave task details for inspect.
        return format!(
            "[background task finished] task_uid={} status={}",
            snapshot.uid,
            snapshot.state.as_str(),
        );
    }

    let header = if let Some(agent_uid) = agent_uid {
        format!("[background task finished] uid={agent_uid} task_uid={} parent_uid={} kind={} mode={} status={} label={}",
            snapshot.uid, snapshot.parent_agent_id, snapshot.kind.as_str(), snapshot.mode.as_str(), snapshot.state.as_str(), serde_json::json!(&snapshot.label))
    } else {
        format!(
            "[background task finished] uid={} agent={} kind={} mode={} status={} label={}",
            snapshot.uid,
            snapshot.parent_agent_id,
            snapshot.kind.as_str(),
            snapshot.mode.as_str(),
            snapshot.state.as_str(),
            serde_json::json!(&snapshot.label)
        )
    };
    match snapshot.error.as_deref() {
        Some(error) => format!("{header}\nerror: {error}"),
        None => format!("{header}\n{}", snapshot.result),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(revision: u64, state: TaskState, mode: TaskMode) -> TaskSnapshot {
        TaskSnapshot {
            uid: "bg-1".into(),
            session_id: "s".into(),
            parent_agent_id: "parent".into(),
            kind: TaskKind::Background,
            mode,
            state,
            revision,
            result: format!("r{revision}"),
            error: None,
            label: "job".into(),
        }
    }

    fn update(revision: u64, state: TaskState) -> TaskStatusUpdate {
        TaskStatusUpdate {
            uid: "bg-1".into(),
            session_id: "s".into(),
            agent_id: "parent".into(),
            state,
            revision,
            note: Some(format!("n{revision}")),
            result: String::new(),
            error: None,
        }
    }

    #[test]
    fn poll_update_overwrites_latest_snapshot_without_auto_delivery() {
        let inbox = Inbox::new();
        inbox.publish_snapshot(snapshot(1, TaskState::Running, TaskMode::Poll));
        inbox.publish_snapshot(snapshot(2, TaskState::Running, TaskMode::Poll));
        assert_eq!(inbox.latest("bg-1").unwrap().revision, 2);
        assert!(inbox.drain_messages().is_empty());
        assert!(inbox.drain_status_for("s", "parent").is_empty());
    }

    #[test]
    fn stale_poll_snapshot_cannot_roll_back_progress() {
        let inbox = Inbox::new();
        assert!(inbox.publish_snapshot(snapshot(5, TaskState::Running, TaskMode::Poll)));
        assert!(!inbox.publish_snapshot(snapshot(4, TaskState::Running, TaskMode::Poll)));
        assert_eq!(inbox.latest("bg-1").unwrap().revision, 5);
    }

    #[test]
    fn terminal_result_is_an_ordinary_message_once() {
        let inbox = Inbox::new();
        let done = snapshot(3, TaskState::Completed, TaskMode::Poll);
        assert!(inbox.publish_terminal(done.clone()));
        assert!(!inbox.publish_terminal(done));
        let messages = inbox.drain_messages();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].content.contains("task_uid=bg-1"));
        assert!(messages[0].content.contains("status=completed"));
        assert!(!messages[0].content.contains("r3"));
        assert!(inbox.drain_messages().is_empty());
    }

    #[test]
    fn non_terminal_snapshot_is_never_queued_as_a_message() {
        let inbox = Inbox::new();
        assert!(!inbox.publish_terminal(snapshot(1, TaskState::Running, TaskMode::Poll)));
        assert_eq!(inbox.pending_message_count(), 0);
    }

    #[test]
    fn subagent_results_only_deliver_completed_and_coalesce_unread_rounds() {
        let inbox = Inbox::new();
        let mut failed = snapshot(1, TaskState::Failed, TaskMode::Poll);
        failed.uid = "task-1".into();
        failed.kind = TaskKind::SubAgent;
        assert!(!inbox.publish_terminal_for_agent(failed, Some("agent-1")));
        assert!(inbox.drain_messages().is_empty());

        let mut first = snapshot(2, TaskState::Completed, TaskMode::Poll);
        first.uid = "task-1".into();
        first.kind = TaskKind::SubAgent;
        assert!(inbox.publish_terminal_for_agent(first, Some("agent-1")));

        let mut second = snapshot(3, TaskState::Completed, TaskMode::Poll);
        second.uid = "task-2".into();
        second.kind = TaskKind::SubAgent;
        second.result = "new round result".into();
        assert!(inbox.publish_terminal_for_agent(second, Some("agent-1")));

        let pending = inbox.pending_messages_for("s", "parent");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].uid, "task-2");
        assert_eq!(pending[0].agent_uid.as_deref(), Some("agent-1"));
        assert!(pending[0].content.contains("new round result"));
    }

    #[test]
    fn linear_updates_are_pushed_in_order_and_consumed_once() {
        let inbox = Inbox::new();
        assert!(inbox.publish_status(update(1, TaskState::Running), 8));
        assert!(inbox.publish_status(update(2, TaskState::Running), 8));
        assert_eq!(inbox.pending_status_count(), 2);
        let drained = inbox.drain_status_for("s", "parent");
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0].revision, 1);
        assert_eq!(drained[1].revision, 2);
        assert!(inbox.drain_status_for("s", "parent").is_empty());
    }

    #[test]
    fn duplicate_or_stale_linear_update_is_dropped() {
        let inbox = Inbox::new();
        assert!(inbox.publish_status(update(3, TaskState::Running), 8));
        assert!(!inbox.publish_status(update(3, TaskState::Running), 8));
        assert!(!inbox.publish_status(update(2, TaskState::Running), 8));
        assert_eq!(inbox.pending_status_count(), 1);
    }

    #[test]
    fn terminal_update_never_enters_the_status_feed() {
        let inbox = Inbox::new();
        assert!(!inbox.publish_status(update(1, TaskState::Completed), 8));
        assert_eq!(inbox.pending_status_count(), 0);
    }

    #[test]
    fn status_feed_keeps_the_newest_updates_under_the_cap() {
        let inbox = Inbox::new();
        for revision in 1..=5 {
            inbox.publish_status(update(revision, TaskState::Running), 3);
        }
        let drained = inbox.drain_status_for("s", "parent");
        let revisions: Vec<u64> = drained.iter().map(|item| item.revision).collect();
        assert_eq!(revisions, vec![3, 4, 5]);
    }

    #[test]
    fn terminal_message_supersedes_pending_status_updates() {
        let inbox = Inbox::new();
        inbox.publish_status(update(1, TaskState::Running), 8);
        inbox.publish_terminal(snapshot(2, TaskState::Completed, TaskMode::Linear));
        assert_eq!(inbox.pending_status_count(), 0);
        assert_eq!(inbox.drain_messages().len(), 1);
    }

    #[test]
    fn messages_are_scoped_to_their_parent_agent() {
        let inbox = Inbox::new();
        inbox.publish_terminal(snapshot(1, TaskState::Completed, TaskMode::Poll));
        assert!(inbox.drain_messages_for("s", "someone-else").is_empty());
        assert_eq!(inbox.drain_messages_for("s", "parent").len(), 1);
    }

    #[test]
    fn status_updates_are_scoped_to_their_parent_agent() {
        let inbox = Inbox::new();
        inbox.publish_status(update(1, TaskState::Running), 8);
        assert!(inbox.drain_status_for("s", "someone-else").is_empty());
        assert_eq!(inbox.drain_status_for("s", "parent").len(), 1);
    }

    #[test]
    fn forget_clears_every_channel_for_one_task() {
        let inbox = Inbox::new();
        inbox.publish_snapshot(snapshot(1, TaskState::Running, TaskMode::Poll));
        inbox.publish_status(update(2, TaskState::Running), 8);
        inbox.publish_terminal(snapshot(3, TaskState::Completed, TaskMode::Poll));
        inbox.forget("bg-1");
        assert!(inbox.latest("bg-1").is_none());
        assert_eq!(inbox.pending_status_count(), 0);
        assert_eq!(inbox.pending_message_count(), 0);
    }

    #[test]
    fn takes_are_harvested_per_agent_and_never_enter_task_mail() {
        let inbox = Inbox::new();
        inbox.publish_speech(
            "s",
            "main",
            1,
            "hello",
            Usage {
                prompt_tokens: 3,
                completion_tokens: 2,
                ..Usage::default()
            },
        );
        inbox.publish_tool_result(
            "s",
            "main",
            ToolTake {
                turn: 1,
                tool: "echo".into(),
                call_id: "call-1".into(),
                text: "OK: hello".into(),
                arguments: Some("{}".into()),
            },
        );
        inbox.publish_run_end("s", "main", 1, TakeOutcome::Completed, "hello");
        inbox.publish_speech("s", "other", 1, "elsewhere", Usage::default());

        let takes = inbox.drain_takes_for("s", "main");
        assert_eq!(takes.len(), 3);
        assert_eq!(takes[0].kind, TakeKind::Speech);
        assert_eq!(takes[0].usage.total(), 5);
        assert_eq!(takes[1].kind, TakeKind::ToolResult);
        assert_eq!(takes[1].tool.as_deref(), Some("echo"));
        assert_eq!(takes[1].call_id.as_deref(), Some("call-1"));
        assert_eq!(takes[2].outcome, Some(TakeOutcome::Completed));
        assert!(takes.iter().all(|take| take.uid.starts_with("take-")));

        assert_eq!(inbox.pending_takes_for("s", "main").len(), 0);
        assert_eq!(inbox.pending_takes_for("s", "other").len(), 1);
        assert_eq!(inbox.pending_message_count(), 0);
        assert_eq!(inbox.pending_status_count(), 0);
    }

    #[test]
    fn take_queue_keeps_the_newest_output_under_the_cap() {
        let inbox = Inbox::new();
        for index in 0..TAKE_LIMIT_PER_AGENT + 2 {
            inbox.publish_speech("s", "main", 1, format!("t{index}"), Usage::default());
        }

        let takes = inbox.drain_takes_for("s", "main");
        assert_eq!(takes.len(), TAKE_LIMIT_PER_AGENT);
        assert_eq!(takes[0].text, "t2");
        assert_eq!(
            takes[TAKE_LIMIT_PER_AGENT - 1].text,
            format!("t{}", TAKE_LIMIT_PER_AGENT + 1)
        );
    }

    fn task_note(kind: TaskListNoteKind, generation: u64, text: &str) -> TaskListNotice {
        TaskListNotice {
            session_id: "s".into(),
            agent_id: "parent".into(),
            slot: "cli/main".into(),
            generation,
            revision: 1,
            kind,
            content: text.into(),
        }
    }

    #[test]
    fn task_notes_are_scoped_replaced_and_coalesced() {
        let inbox = Inbox::new();
        inbox.publish_task_note(task_note(TaskListNoteKind::Reminder, 0, "first reminder"));
        inbox.publish_task_note(task_note(TaskListNoteKind::Reminder, 0, "newest reminder"));
        inbox.publish_task_note(task_note(TaskListNoteKind::AutoCompleted, 0, "completed a"));
        inbox.publish_task_note(task_note(TaskListNoteKind::AutoCompleted, 0, "completed b"));
        assert_eq!(inbox.pending_task_note_count(), 2);
        assert!(inbox.drain_task_notes_for("s", "someone-else").is_empty());
        let notes = inbox.drain_task_notes_for("s", "parent");
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].kind, TaskListNoteKind::Reminder);
        assert_eq!(notes[0].content, "newest reminder");
        assert_eq!(notes[1].kind, TaskListNoteKind::AutoCompleted);
        assert_eq!(notes[1].content, "completed a\ncompleted b");
        assert_eq!(inbox.pending_task_note_count(), 0);
    }

    #[test]
    fn task_notes_never_count_as_ordinary_task_mail() {
        let inbox = Inbox::new();
        inbox.publish_task_note(task_note(TaskListNoteKind::Reminder, 0, "reminder"));
        assert_eq!(inbox.pending_message_count(), 0);
        assert!(inbox.drain_messages_for("s", "parent").is_empty());
        assert_eq!(inbox.pending_task_notes_for("s", "parent").len(), 1);
    }
}

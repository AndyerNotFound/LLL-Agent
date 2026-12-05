mod feedback;

pub(crate) use self::feedback::{
    AttemptBlocked, AttemptVerdict, FeedbackRun, PriorityInbox, RunningTool, ToolBlocked,
};

use crate::feedback::{FeedbackEvent, FeedbackId};
use crate::task::{TaskKind, TaskMode, TaskRecord, TaskState};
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

/// An ordinary inbox message. Terminal task results travel through this type, which is
/// why they are indistinguishable from any other queued message once delivered.
#[derive(Clone, Debug)]
pub struct InboxMessage {
    pub uid: String,
    pub session_id: String,
    pub agent_id: String,
    pub status: TaskState,
    pub content: String,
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

    /// Queue the terminal result of a task as an ordinary message.
    ///
    /// Idempotent per UID: the same task can never enqueue two completion messages.
    /// Pending status updates for the task are dropped because the completion message
    /// already supersedes them.
    pub fn publish_terminal(&self, snapshot: TaskSnapshot) -> bool {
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
        let content = terminal_content(&snapshot);
        state.terminal.push_back(InboxMessage {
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
    /// `query_task` uses this so that querying a single task never discards the pending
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

fn terminal_content(snapshot: &TaskSnapshot) -> String {
    let header = format!(
        "[background task finished] uid={} agent={} kind={} mode={} status={}",
        snapshot.uid,
        snapshot.parent_agent_id,
        snapshot.kind.as_str(),
        snapshot.mode.as_str(),
        snapshot.state.as_str()
    );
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
        assert!(messages[0].content.contains("r3"));
        assert!(messages[0].content.contains("status=completed"));
        assert!(inbox.drain_messages().is_empty());
    }

    #[test]
    fn non_terminal_snapshot_is_never_queued_as_a_message() {
        let inbox = Inbox::new();
        assert!(!inbox.publish_terminal(snapshot(1, TaskState::Running, TaskMode::Poll)));
        assert_eq!(inbox.pending_message_count(), 0);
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
}

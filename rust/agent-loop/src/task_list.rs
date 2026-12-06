//! Persistent, per-conversation task lists.
//!
//! A task list is deliberately small and explicit: it is the plan a model is working
//! through, not a second transcript. Every change carries a revision so a model that
//! planned against an older view cannot silently overwrite a status a user changed from
//! the CLI.
//!
//! Completion comes in two shapes:
//!
//! * manual — a status change from the model or the user;
//! * automatic — a structured criterion over tool results. The criterion is authored by
//!   the model, but evaluated here without another model call, so a completion claim
//!   never depends on the model remembering to claim it.
//!
//! The list is addressed by an opaque conversation slot. The root CLI and daemon use a
//! stable slot; each one-shot run starts a new slot unless `--conversation` names one.
//! A sub-agent uses its stable agent UID, which means a reroll (a new UID) naturally
//! starts with an empty list. The daemon root can additionally advance a generation for
//! the same slot.

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
#[cfg(all(test, unix))]
use std::os::unix::fs::PermissionsExt;

pub const TASK_LIST_TOOL: &str = "update_task_list";
pub const DEFAULT_REMIND_EVERY_ROUNDS: u32 = 3;
pub const MAX_TASKS: usize = 128;
pub const MAX_TASK_ID_BYTES: usize = 64;
pub const MAX_TASK_CONTENT_BYTES: usize = 2000;
pub const MAX_CONVERSATION_BYTES: usize = 256;
pub const MAX_CRITERION_CONDITIONS: usize = 16;
pub const MAX_OUTPUT_CONTAINS_BYTES: usize = 512;
pub const MAX_REMIND_EVERY_ROUNDS: u32 = 1000;
pub const MAX_SLOTS: usize = 256;
const STATE_VERSION: u32 = 1;
const INDEX_LIMIT_BYTES: u64 = 1024 * 1024;
const LIST_LIMIT_BYTES: u64 = 4 * 1024 * 1024;
const LOCK_WAIT: Duration = Duration::from_secs(2);

/// One of the four user-visible states.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Waiting,
    InProgress,
    Completed,
    Cancelled,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "waiting" => Some(Self::Waiting),
            "in_progress" => Some(Self::InProgress),
            "completed" => Some(Self::Completed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// How a condition matches a tool call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionStatus {
    #[default]
    Ok,
    Error,
    Any,
}

/// One deterministic completion condition over a tool result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCondition {
    /// Exact tool name, or `*` to match every tool.
    pub tool: String,
    #[serde(default)]
    pub status: ConditionStatus,
    /// Case-sensitive substring of the tool result body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_contains: Option<String>,
    /// Number of matching tool results needed for this condition.
    #[serde(default = "default_min_count")]
    pub min_count: u32,
}

impl ToolCondition {
    fn matches(&self, observation: &ToolObservation) -> bool {
        if self.tool != "*" && self.tool != observation.tool {
            return false;
        }
        match self.status {
            ConditionStatus::Ok if !observation.ok => return false,
            ConditionStatus::Error if observation.ok => return false,
            ConditionStatus::Ok | ConditionStatus::Error | ConditionStatus::Any => {}
        }
        self.output_contains
            .as_deref()
            .is_none_or(|needle| observation.content.contains(needle))
    }

    fn render(&self) -> String {
        let status = match self.status {
            ConditionStatus::Ok => "ok",
            ConditionStatus::Error => "error",
            ConditionStatus::Any => "any",
        };
        let mut text = format!("tool={:?} status={status}", self.tool);
        if let Some(needle) = self.output_contains.as_deref() {
            text.push_str(&format!(" contains={needle:?}"));
        }
        if self.min_count != 1 {
            text.push_str(&format!(" min_count={}", self.min_count));
        }
        text
    }
}

fn default_min_count() -> u32 {
    1
}

fn default_remind_every() -> u32 {
    DEFAULT_REMIND_EVERY_ROUNDS
}

/// Exactly one of `all` and `any` must be present.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Criterion {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<Vec<ToolCondition>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub any: Option<Vec<ToolCondition>>,
}

impl Criterion {
    pub fn all(conditions: Vec<ToolCondition>) -> Self {
        Self {
            all: Some(conditions),
            any: None,
        }
    }

    pub fn any(conditions: Vec<ToolCondition>) -> Self {
        Self {
            all: None,
            any: Some(conditions),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let (conditions, label) = match (&self.all, &self.any) {
            (Some(conditions), None) => (conditions, "all"),
            (None, Some(conditions)) => (conditions, "any"),
            (None, None) => return Err("criterion needs either all or any".into()),
            (Some(_), Some(_)) => return Err("criterion cannot contain both all and any".into()),
        };
        if conditions.is_empty() || conditions.len() > MAX_CRITERION_CONDITIONS {
            return Err(format!(
                "criterion {label} must contain between 1 and {MAX_CRITERION_CONDITIONS} conditions"
            ));
        }
        for condition in conditions {
            condition.validate()?;
        }
        Ok(())
    }

    pub fn conditions(&self) -> &[ToolCondition] {
        self.all
            .as_deref()
            .or(self.any.as_deref())
            .unwrap_or(&[])
    }

    pub fn condition_count(&self) -> usize {
        self.conditions().len()
    }

    fn is_satisfied(&self, matched: &[u64]) -> bool {
        if let Some(all) = &self.all {
            all.iter().enumerate().all(|(index, condition)| {
                matched.get(index).copied().unwrap_or(0) >= u64::from(condition.min_count)
            })
        } else if let Some(any) = &self.any {
            any.iter().enumerate().any(|(index, condition)| {
                matched.get(index).copied().unwrap_or(0) >= u64::from(condition.min_count)
            })
        } else {
            false
        }
    }

    fn render(&self) -> String {
        let (label, conditions) = match (&self.all, &self.any) {
            (Some(conditions), _) => ("all", conditions),
            (None, Some(conditions)) => ("any", conditions),
            (None, None) => return "invalid".into(),
        };
        let body = conditions
            .iter()
            .map(ToolCondition::render)
            .collect::<Vec<_>>()
            .join("; ");
        format!("{label}({body})")
    }
}

impl ToolCondition {
    fn validate(&self) -> Result<(), String> {
        if self.tool.is_empty()
            || self.tool.len() > 128
            || self
                .tool
                .chars()
                .any(|character| character.is_control() || character.is_whitespace())
        {
            return Err("criterion tool must be 1-128 non-whitespace characters".into());
        }
        if let Some(needle) = self.output_contains.as_deref() {
            if needle.is_empty() || needle.len() > MAX_OUTPUT_CONTAINS_BYTES {
                return Err(format!(
                    "criterion output_contains must contain 1-{MAX_OUTPUT_CONTAINS_BYTES} bytes"
                ));
            }
        }
        if !(1..=1000).contains(&self.min_count) {
            return Err("criterion min_count must be between 1 and 1000".into());
        }
        Ok(())
    }
}

/// Per-task completion policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionMode {
    #[default]
    Manual,
    Auto,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompletionSpec {
    #[serde(default)]
    pub mode: CompletionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criterion: Option<Criterion>,
}

impl CompletionSpec {
    pub fn manual() -> Self {
        Self::default()
    }

    pub fn auto(criterion: Criterion) -> Self {
        Self {
            mode: CompletionMode::Auto,
            criterion: Some(criterion),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        match (self.mode, &self.criterion) {
            (CompletionMode::Manual, None) => Ok(()),
            (CompletionMode::Manual, Some(_)) => {
                Err("manual completion must not carry a criterion".into())
            }
            (CompletionMode::Auto, None) => {
                Err("automatic completion requires a criterion".into())
            }
            (CompletionMode::Auto, Some(criterion)) => criterion.validate(),
        }
    }

    pub fn condition_count(&self) -> usize {
        match self.mode {
            CompletionMode::Manual => 0,
            CompletionMode::Auto => self
                .criterion
                .as_ref()
                .map(Criterion::condition_count)
                .unwrap_or(0),
        }
    }

    pub fn render(&self) -> String {
        match self.mode {
            CompletionMode::Manual => "manual".into(),
            CompletionMode::Auto => format!(
                "auto {}",
                self.criterion
                    .as_ref()
                    .map(Criterion::render)
                    .unwrap_or_else(|| "invalid".into())
            ),
        }
    }
}

/// One task as submitted by the model.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskDraft {
    pub id: String,
    pub content: String,
    pub status: TaskStatus,
    #[serde(default)]
    pub completion: CompletionSpec,
}

impl TaskDraft {
    fn validate(&self) -> Result<(), String> {
        if !valid_task_id(&self.id) {
            return Err(format!(
                "task id must be 1-{MAX_TASK_ID_BYTES} ASCII letters, digits, '.', '_' or '-'"
            ));
        }
        if !valid_content(&self.content) {
            return Err(format!(
                "task content must be nonempty and at most {MAX_TASK_CONTENT_BYTES} bytes"
            ));
        }
        self.completion.validate()
    }
}

/// A task as exposed to hosts and the CLI.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskView {
    pub id: String,
    pub content: String,
    pub status: TaskStatus,
    pub completion: CompletionSpec,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCounts {
    pub waiting: usize,
    pub in_progress: usize,
    pub completed: usize,
    pub cancelled: usize,
}

impl TaskCounts {
    fn of(tasks: &[TaskItem]) -> Self {
        let mut counts = Self::default();
        for task in tasks {
            match task.status {
                TaskStatus::Waiting => counts.waiting += 1,
                TaskStatus::InProgress => counts.in_progress += 1,
                TaskStatus::Completed => counts.completed += 1,
                TaskStatus::Cancelled => counts.cancelled += 1,
            }
        }
        counts
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskListView {
    pub conversation: String,
    pub generation: u64,
    pub revision: u64,
    pub reminder_every_rounds: u32,
    pub counts: TaskCounts,
    pub tasks: Vec<TaskView>,
}

impl TaskListView {
    /// Compact, model-facing rendering used as the tool result.
    pub fn render_text(&self) -> String {
        let mut text = format!(
            "task list revision {} (generation {}, conversation {})\n",
            self.revision, self.generation, self.conversation
        );
        text.push_str(&format!(
            "repeat reminder every {} model steps (0 disables)\n",
            self.reminder_every_rounds
        ));
        text.push_str(&format!(
            "counts: waiting {}, in_progress {}, completed {}, cancelled {}\n",
            self.counts.waiting,
            self.counts.in_progress,
            self.counts.completed,
            self.counts.cancelled
        ));
        if self.tasks.is_empty() {
            text.push_str("no tasks\n");
            return text;
        }
        for task in &self.tasks {
            text.push_str(&format!(
                "- [{}] {}: {}\n  completion: {}\n",
                task.id,
                task.status.as_str(),
                task.content,
                task.completion.render()
            ));
        }
        text
    }

    /// Human-facing CLI rendering. Task content is shown verbatim; it is the user's
    /// own data, and hiding it would make the command useless.
    pub fn render_human(&self) -> String {
        let mut text = format!(
            "conversation {} · generation {} · revision {}\n",
            self.conversation, self.generation, self.revision
        );
        text.push_str(&format!(
            "reminder: every {} model steps (0 = off)\n",
            self.reminder_every_rounds
        ));
        text.push_str(&format!(
            "{} waiting, {} in progress, {} completed, {} cancelled\n",
            self.counts.waiting,
            self.counts.in_progress,
            self.counts.completed,
            self.counts.cancelled
        ));
        if self.tasks.is_empty() {
            text.push_str("empty task list\n");
            return text;
        }
        for task in &self.tasks {
            text.push_str(&format!(
                "{:<12} {:<24} {}\n",
                task.status.as_str(),
                task.id,
                task.content.replace('\n', " ")
            ));
        }
        text
    }
}

/// One observed tool result. `content` is the raw body, without the `OK:`/`ERROR:` prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolObservation {
    pub tool: String,
    pub ok: bool,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoCompleted {
    pub id: String,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoCompletedBatch {
    pub generation: u64,
    pub revision: u64,
    pub tasks: Vec<AutoCompleted>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskReminder {
    pub generation: u64,
    pub revision: u64,
    pub content: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskListClock {
    pub generation: u64,
    pub revision: u64,
    pub reminder_every_rounds: u32,
}

/// User-facing mutation carried over the local daemon protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskAction {
    List,
    Add,
    SetStatus,
    Remove,
    SetReminder,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskRequest {
    pub action: TaskAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every_rounds: Option<u32>,
}

impl TaskRequest {
    pub fn validate(&self) -> Result<(), String> {
        match self.action {
            TaskAction::List => {
                if self.id.is_some()
                    || self.content.is_some()
                    || self.status.is_some()
                    || self.every_rounds.is_some()
                {
                    return Err("task list accepts no mutation fields".into());
                }
            }
            TaskAction::Add => {
                let content = self
                    .content
                    .as_deref()
                    .ok_or("task add requires content")?;
                if !valid_content(content) {
                    return Err(format!(
                        "task content must be nonempty and at most {MAX_TASK_CONTENT_BYTES} bytes"
                    ));
                }
                if let Some(id) = self.id.as_deref() {
                    if !valid_task_id(id) {
                        return Err(format!(
                            "task id must be 1-{MAX_TASK_ID_BYTES} ASCII letters, digits, '.', '_' or '-'"
                        ));
                    }
                }
                if self.every_rounds.is_some() {
                    return Err("task add does not accept a reminder interval".into());
                }
            }
            TaskAction::SetStatus => {
                let id = self.id.as_deref().ok_or("task status requires an id")?;
                if !valid_task_id(id) {
                    return Err("task status requires a valid id".into());
                }
                if self.status.is_none() {
                    return Err("task status requires a state".into());
                }
                if self.content.is_some() || self.every_rounds.is_some() {
                    return Err("task status only accepts id and state".into());
                }
            }
            TaskAction::Remove => {
                let id = self.id.as_deref().ok_or("task remove requires an id")?;
                if !valid_task_id(id) {
                    return Err("task remove requires a valid id".into());
                }
                if self.content.is_some()
                    || self.status.is_some()
                    || self.every_rounds.is_some()
                {
                    return Err("task remove only accepts an id".into());
                }
            }
            TaskAction::SetReminder => {
                let every = self
                    .every_rounds
                    .ok_or("task remind requires an interval")?;
                if every > MAX_REMIND_EVERY_ROUNDS {
                    return Err(format!(
                        "task reminder interval must be between 0 and {MAX_REMIND_EVERY_ROUNDS}"
                    ));
                }
                if self.id.is_some() || self.content.is_some() || self.status.is_some() {
                    return Err("task remind only accepts an interval".into());
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskListNoteKind {
    Reminder,
    AutoCompleted,
}

/// Low-priority inbox traffic produced by a task list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskListNotice {
    pub session_id: String,
    pub agent_id: String,
    pub slot: String,
    pub generation: u64,
    pub revision: u64,
    pub kind: TaskListNoteKind,
    pub content: String,
}

#[derive(Clone, Debug)]
pub enum TaskListError {
    Conflict(TaskListView),
    NotFound(String),
    Invalid(String),
    State,
}

impl fmt::Display for TaskListError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict(_) => write!(formatter, "task list revision conflict"),
            Self::NotFound(id) => write!(formatter, "task {id} is not in the task list"),
            Self::Invalid(message) => write!(formatter, "{message}"),
            Self::State => write!(formatter, "task list state is unavailable"),
        }
    }
}

impl std::error::Error for TaskListError {}

fn valid_task_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_TASK_ID_BYTES
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn valid_content(content: &str) -> bool {
    !content.trim().is_empty()
        && content.len() <= MAX_TASK_CONTENT_BYTES
        && !content
            .chars()
            .any(|character| character.is_control() && character != '\n' && character != '\t')
}

fn valid_conversation(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= MAX_CONVERSATION_BYTES
        && !value.chars().any(char::is_control)
}

/// Default persistent state root. `LLL_AGENT_STATE_DIR` wins, then
/// `$XDG_STATE_HOME/lll-agent`, then `$HOME/.local/state/lll-agent`.
///
/// The returned path is the base directory; the store itself lives in its
/// `task-lists` child.
pub fn default_state_dir() -> Result<PathBuf, String> {
    let base = if let Some(value) = std::env::var_os("LLL_AGENT_STATE_DIR") {
        let path = PathBuf::from(value);
        if path.as_os_str().is_empty() {
            return Err("LLL_AGENT_STATE_DIR must not be empty".into());
        }
        path
    } else if let Some(value) = std::env::var_os("XDG_STATE_HOME") {
        let path = PathBuf::from(value);
        if path.as_os_str().is_empty() || !path.is_absolute() {
            return Err("XDG_STATE_HOME must be an absolute path".into());
        }
        path.join("lll-agent")
    } else if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("lll-agent")
    } else {
        return Err("could not determine a state directory; set LLL_AGENT_STATE_DIR".into());
    };
    std::path::absolute(&base).map_err(|_| "could not resolve the state directory".to_string())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskItem {
    id: String,
    content: String,
    status: TaskStatus,
    #[serde(default)]
    completion: CompletionSpec,
    #[serde(default)]
    armed_after: u64,
    #[serde(default)]
    matched: Vec<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskListState {
    version: u32,
    slot: String,
    generation: u64,
    revision: u64,
    #[serde(default = "default_remind_every")]
    reminder_every_rounds: u32,
    #[serde(default)]
    next_observation: u64,
    #[serde(default)]
    tasks: Vec<TaskItem>,
}

impl TaskListState {
    fn new(slot: &str, generation: u64) -> Self {
        Self {
            version: STATE_VERSION,
            slot: slot.into(),
            generation,
            revision: 0,
            reminder_every_rounds: DEFAULT_REMIND_EVERY_ROUNDS,
            next_observation: 0,
            tasks: Vec::new(),
        }
    }

    fn validate(&self, slot: &str, generation: u64) -> Result<(), String> {
        if self.version != STATE_VERSION {
            return Err("unsupported task list state version".into());
        }
        if self.slot != slot || self.generation != generation {
            return Err("task list state does not match its conversation".into());
        }
        if self.tasks.len() > MAX_TASKS {
            return Err("task list state contains too many tasks".into());
        }
        if self.reminder_every_rounds > MAX_REMIND_EVERY_ROUNDS {
            return Err("task list reminder interval is out of range".into());
        }
        let mut ids = BTreeSet::new();
        for task in &self.tasks {
            let draft = TaskDraft {
                id: task.id.clone(),
                content: task.content.clone(),
                status: task.status,
                completion: task.completion.clone(),
            };
            draft.validate()?;
            if !ids.insert(task.id.as_str()) {
                return Err("task list state contains a duplicate task id".into());
            }
        }
        Ok(())
    }

    fn normalize(&mut self) {
        for task in &mut self.tasks {
            let count = task.completion.condition_count();
            if count == 0 {
                task.matched.clear();
                task.armed_after = 0;
            } else {
                task.matched.resize(count, 0);
                task.armed_after = task.armed_after.min(self.next_observation);
            }
        }
    }

    fn view(&self) -> TaskListView {
        TaskListView {
            conversation: self.slot.clone(),
            generation: self.generation,
            revision: self.revision,
            reminder_every_rounds: self.reminder_every_rounds,
            counts: TaskCounts::of(&self.tasks),
            tasks: self
                .tasks
                .iter()
                .map(|task| TaskView {
                    id: task.id.clone(),
                    content: task.content.clone(),
                    status: task.status,
                    completion: task.completion.clone(),
                })
                .collect(),
        }
    }

    fn replace_tasks(
        &mut self,
        drafts: Vec<TaskDraft>,
        reminder_every: Option<u32>,
    ) -> Result<(), TaskListError> {
        if drafts.len() > MAX_TASKS {
            return Err(TaskListError::Invalid(format!(
                "task list may contain at most {MAX_TASKS} tasks"
            )));
        }
        if let Some(every) = reminder_every {
            if every > MAX_REMIND_EVERY_ROUNDS {
                return Err(TaskListError::Invalid(format!(
                    "reminder interval must be between 0 and {MAX_REMIND_EVERY_ROUNDS}"
                )));
            }
        }
        let mut seen = BTreeSet::new();
        let mut tasks = Vec::with_capacity(drafts.len());
        for draft in drafts {
            draft.validate().map_err(TaskListError::Invalid)?;
            if !seen.insert(draft.id.clone()) {
                return Err(TaskListError::Invalid(format!(
                    "duplicate task id {}",
                    draft.id
                )));
            }
            let old = self.tasks.iter().find(|task| task.id == draft.id);
            let rearm = old.is_none_or(|old| {
                old.content != draft.content
                    || old.completion != draft.completion
                    || (old.status != TaskStatus::InProgress
                        && draft.status == TaskStatus::InProgress)
            });
            let (armed_after, mut matched) = match old {
                Some(old) if !rearm => (old.armed_after, old.matched.clone()),
                _ => (self.next_observation, Vec::new()),
            };
            matched.resize(draft.completion.condition_count(), 0);
            tasks.push(TaskItem {
                id: draft.id,
                content: draft.content,
                status: draft.status,
                completion: draft.completion,
                armed_after,
                matched,
            });
        }
        self.tasks = tasks;
        if let Some(every) = reminder_every {
            self.reminder_every_rounds = every;
        }
        self.revision = self.revision.saturating_add(1);
        Ok(())
    }

    fn observe(&mut self, observations: &[ToolObservation]) -> (bool, bool, Vec<AutoCompleted>) {
        let mut counts_changed = false;
        let mut status_changed = false;
        let mut completed = Vec::new();
        for observation in observations {
            let sequence = self.next_observation;
            self.next_observation = self.next_observation.saturating_add(1);
            for task in &mut self.tasks {
                if task.status != TaskStatus::InProgress {
                    continue;
                }
                let Some(criterion) = task.completion.criterion.as_ref() else {
                    continue;
                };
                if task.completion.mode != CompletionMode::Auto
                    || sequence < task.armed_after
                {
                    continue;
                }
                let mut matched_any = false;
                for (index, condition) in criterion.conditions().iter().enumerate() {
                    if condition.matches(observation) {
                        if let Some(count) = task.matched.get_mut(index) {
                            *count = count.saturating_add(1);
                            matched_any = true;
                        }
                    }
                }
                if matched_any {
                    counts_changed = true;
                }
                if criterion.is_satisfied(&task.matched) {
                    task.status = TaskStatus::Completed;
                    status_changed = true;
                    completed.push(AutoCompleted {
                        id: task.id.clone(),
                        content: task.content.clone(),
                    });
                }
            }
        }
        (counts_changed, status_changed, completed)
    }

    fn reminder(&self) -> Option<TaskReminder> {
        let active: Vec<_> = self
            .tasks
            .iter()
            .filter(|task| task.status == TaskStatus::InProgress)
            .collect();
        if active.is_empty() {
            return None;
        }
        let mut content = format!(
            "[task list reminder] revision={}; only in-progress tasks are shown. Use {TASK_LIST_TOOL} to update the list.\n",
            self.revision
        );
        for task in active {
            let auto = if task.completion.mode == CompletionMode::Auto {
                " (auto)"
            } else {
                ""
            };
            content.push_str(&format!(
                "- [{}] {}{}\n",
                task.id, task.content, auto
            ));
        }
        Some(TaskReminder {
            generation: self.generation,
            revision: self.revision,
            content,
        })
    }

    fn next_user_id(&self) -> String {
        for index in 1..=u32::MAX {
            let id = format!("task-{index}");
            if !self.tasks.iter().any(|task| task.id == id) {
                return id;
            }
        }
        "task".into()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IndexFile {
    #[serde(default)]
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_active: Option<String>,
    #[serde(default)]
    slots: BTreeMap<String, IndexSlot>,
}

impl IndexFile {
    fn validate(&self) -> Result<(), String> {
        if self.version != STATE_VERSION {
            return Err("unsupported task list index version".into());
        }
        if self.slots.len() > MAX_SLOTS {
            return Err("task list index contains too many conversations".into());
        }
        for slot in self.slots.keys() {
            if !valid_conversation(slot) {
                return Err("task list index contains an invalid conversation".into());
            }
        }
        if let Some(slot) = self.last_active.as_deref() {
            if !valid_conversation(slot) {
                return Err("task list index has an invalid active conversation".into());
            }
        }
        Ok(())
    }
}

impl Default for IndexFile {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            last_active: None,
            slots: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IndexSlot {
    #[serde(default)]
    generation: u64,
    #[serde(default)]
    updated_at: u64,
}

struct SlotRuntime {
    generation: u64,
    list: Option<TaskListState>,
}

struct StoreInner {
    index: IndexFile,
    slots: HashMap<String, SlotRuntime>,
}

/// A cloneable, process-local handle. Persistence is opt-in with [`TaskListStore::open`];
/// library hosts and tests use [`TaskListStore::memory`] and never touch disk.
#[derive(Clone)]
pub struct TaskListStore {
    inner: Arc<Mutex<StoreInner>>,
    disk: Option<Arc<DiskStore>>,
}

impl Default for TaskListStore {
    fn default() -> Self {
        Self::memory()
    }
}

impl TaskListStore {
    pub fn memory() -> Self {
        Self {
            inner: Arc::new(Mutex::new(StoreInner {
                index: IndexFile::default(),
                slots: HashMap::new(),
            })),
            disk: None,
        }
    }

    /// Open (or lazily create) a task-list state directory under `base`. The actual files
    /// live in `base/task-lists`, which is created with mode 0700 on Unix.
    pub fn open(base: impl AsRef<Path>) -> Result<Self, String> {
        let disk = DiskStore::new(base.as_ref().to_path_buf());
        let index = disk.load_index()?.unwrap_or_default();
        index.validate()?;
        Ok(Self {
            inner: Arc::new(Mutex::new(StoreInner {
                index,
                slots: HashMap::new(),
            })),
            disk: Some(Arc::new(disk)),
        })
    }

    pub fn last_active(&self) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .index
            .last_active
            .clone()
    }

    pub fn view(&self, slot: &str) -> Result<TaskListView, TaskListError> {
        let mut inner = self.lock()?;
        inner.load_slot(slot, self.disk.as_deref())?;
        let list = inner
            .slots
            .get(slot)
            .and_then(|runtime| runtime.list.as_ref())
            .ok_or(TaskListError::State)?;
        Ok(list.view())
    }

    pub fn clock(&self, slot: &str) -> Result<TaskListClock, TaskListError> {
        let mut inner = self.lock()?;
        inner.load_slot(slot, self.disk.as_deref())?;
        let list = inner
            .slots
            .get(slot)
            .and_then(|runtime| runtime.list.as_ref())
            .ok_or(TaskListError::State)?;
        Ok(TaskListClock {
            generation: list.generation,
            revision: list.revision,
            reminder_every_rounds: list.reminder_every_rounds,
        })
    }

    pub fn reminder(&self, slot: &str) -> Result<Option<TaskReminder>, TaskListError> {
        let mut inner = self.lock()?;
        inner.load_slot(slot, self.disk.as_deref())?;
        Ok(inner
            .slots
            .get(slot)
            .and_then(|runtime| runtime.list.as_ref())
            .ok_or(TaskListError::State)?
            .reminder())
    }

    pub fn update(
        &self,
        slot: &str,
        expected_revision: u64,
        tasks: Vec<TaskDraft>,
        reminder_every: Option<u32>,
    ) -> Result<TaskListView, TaskListError> {
        let mut inner = self.lock()?;
        inner.load_slot(slot, self.disk.as_deref())?;
        let current = inner
            .slots
            .get(slot)
            .and_then(|runtime| runtime.list.clone())
            .ok_or(TaskListError::State)?;
        if current.revision != expected_revision {
            return Err(TaskListError::Conflict(current.view()));
        }
        let mut next = current;
        next.replace_tasks(tasks, reminder_every)?;
        self.commit(&mut inner, slot, next)
    }

    pub fn add(
        &self,
        slot: &str,
        id: Option<String>,
        content: impl Into<String>,
        status: TaskStatus,
    ) -> Result<TaskListView, TaskListError> {
        let content = content.into();
        let mut inner = self.lock()?;
        inner.load_slot(slot, self.disk.as_deref())?;
        let mut next = inner
            .slots
            .get(slot)
            .and_then(|runtime| runtime.list.clone())
            .ok_or(TaskListError::State)?;
        let id = id.unwrap_or_else(|| next.next_user_id());
        if !valid_task_id(&id) {
            return Err(TaskListError::Invalid(format!(
                "task id must be 1-{MAX_TASK_ID_BYTES} ASCII letters, digits, '.', '_' or '-'"
            )));
        }
        if next.tasks.iter().any(|task| task.id == id) {
            return Err(TaskListError::Invalid(format!(
                "task id {id} already exists"
            )));
        }
        if !valid_content(&content) {
            return Err(TaskListError::Invalid(format!(
                "task content must be nonempty and at most {MAX_TASK_CONTENT_BYTES} bytes"
            )));
        }
        next.tasks.push(TaskItem {
            id,
            content,
            status,
            completion: CompletionSpec::manual(),
            armed_after: next.next_observation,
            matched: Vec::new(),
        });
        next.revision = next.revision.saturating_add(1);
        self.commit(&mut inner, slot, next)
    }

    pub fn set_status(
        &self,
        slot: &str,
        id: &str,
        status: TaskStatus,
    ) -> Result<TaskListView, TaskListError> {
        let mut inner = self.lock()?;
        inner.load_slot(slot, self.disk.as_deref())?;
        let mut next = inner
            .slots
            .get(slot)
            .and_then(|runtime| runtime.list.clone())
            .ok_or(TaskListError::State)?;
        let position = next
            .tasks
            .iter()
            .position(|task| task.id == id)
            .ok_or_else(|| TaskListError::NotFound(id.into()))?;
        if next.tasks[position].status == status {
            return Ok(next.view());
        }
        let rearm = status == TaskStatus::InProgress
            && next.tasks[position].status != TaskStatus::InProgress;
        next.tasks[position].status = status;
        if rearm {
            let next_observation = next.next_observation;
            next.tasks[position].armed_after = next_observation;
            next.tasks[position].matched.fill(0);
        }
        next.revision = next.revision.saturating_add(1);
        self.commit(&mut inner, slot, next)
    }

    pub fn remove(&self, slot: &str, id: &str) -> Result<TaskListView, TaskListError> {
        let mut inner = self.lock()?;
        inner.load_slot(slot, self.disk.as_deref())?;
        let mut next = inner
            .slots
            .get(slot)
            .and_then(|runtime| runtime.list.clone())
            .ok_or(TaskListError::State)?;
        let position = next
            .tasks
            .iter()
            .position(|task| task.id == id)
            .ok_or_else(|| TaskListError::NotFound(id.into()))?;
        next.tasks.remove(position);
        next.revision = next.revision.saturating_add(1);
        self.commit(&mut inner, slot, next)
    }

    pub fn set_reminder(&self, slot: &str, every: u32) -> Result<TaskListView, TaskListError> {
        if every > MAX_REMIND_EVERY_ROUNDS {
            return Err(TaskListError::Invalid(format!(
                "reminder interval must be between 0 and {MAX_REMIND_EVERY_ROUNDS}"
            )));
        }
        let mut inner = self.lock()?;
        inner.load_slot(slot, self.disk.as_deref())?;
        let mut next = inner
            .slots
            .get(slot)
            .and_then(|runtime| runtime.list.clone())
            .ok_or(TaskListError::State)?;
        if next.reminder_every_rounds == every {
            return Ok(next.view());
        }
        next.reminder_every_rounds = every;
        next.revision = next.revision.saturating_add(1);
        self.commit(&mut inner, slot, next)
    }

    /// Advance one conversation slot to a new task-list generation. The old generation
    /// file is never edited or deleted, so a reroll cannot erase the previous plan.
    pub fn advance_generation(&self, slot: &str) -> Result<u64, String> {
        if !valid_conversation(slot) {
            return Err("conversation must be nonempty and at most 256 bytes".into());
        }
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "task list state is unavailable".to_string())?;
        inner
            .ensure_slot(slot)
            .map_err(|error| error.to_string())?;
        let mut next_index = inner.index.clone();
        let entry = next_index
            .slots
            .entry(slot.into())
            .or_default();
        entry.generation = entry.generation.saturating_add(1);
        entry.updated_at = now_millis();
        let generation = entry.generation;
        next_index.last_active = Some(slot.into());
        if let Some(disk) = &self.disk {
            let _guard = disk
                .lock()
                .map_err(|_| "task list state is unavailable".to_string())?;
            disk.write_index(&next_index)
                .map_err(|_| "task list state is unavailable".to_string())?;
        }
        inner.index = next_index;
        inner.slots.insert(
            slot.into(),
            SlotRuntime {
                generation,
                list: Some(TaskListState::new(slot, generation)),
            },
        );
        Ok(generation)
    }

    /// Record tool results against every automatic task in `slot`.
    ///
    /// Returns a batch only when a task actually completed. Match counters are persisted
    /// when they change, but the revision only advances on a status change; a mere counter
    /// must not invalidate a model's otherwise-current list.
    pub fn observe_tool_results(
        &self,
        slot: &str,
        observations: &[ToolObservation],
    ) -> Result<Option<AutoCompletedBatch>, TaskListError> {
        if observations.is_empty() {
            return Ok(None);
        }
        let mut inner = self.lock()?;
        inner.load_slot(slot, self.disk.as_deref())?;
        let current = inner
            .slots
            .get(slot)
            .and_then(|runtime| runtime.list.clone())
            .ok_or(TaskListError::State)?;
        if !current.tasks.iter().any(|task| {
            task.status == TaskStatus::InProgress
                && task.completion.mode == CompletionMode::Auto
        }) {
            return Ok(None);
        }
        let mut next = current;
        let (counts_changed, status_changed, completed) = next.observe(observations);
        if !counts_changed && !status_changed {
            return Ok(None);
        }
        if status_changed {
            next.revision = next.revision.saturating_add(1);
        }
        let generation = next.generation;
        let revision = next.revision;
        let mut next_index = inner.index.clone();
        if let Some(entry) = next_index.slots.get_mut(slot) {
            entry.updated_at = now_millis();
        }
        next_index.last_active = Some(slot.into());
        if let Some(disk) = &self.disk {
            let _guard = disk
                .lock()
                .map_err(|_| TaskListError::State)?;
            disk.write_slot(&next).map_err(|_| TaskListError::State)?;
            disk.write_index(&next_index)
                .map_err(|_| TaskListError::State)?;
        }
        inner.index = next_index;
        inner.slots.insert(
            slot.into(),
            SlotRuntime {
                generation,
                list: Some(next),
            },
        );
        if completed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(AutoCompletedBatch {
                generation,
                revision,
                tasks: completed,
            }))
        }
    }

    fn commit(
        &self,
        inner: &mut StoreInner,
        slot: &str,
        next: TaskListState,
    ) -> Result<TaskListView, TaskListError> {
        let mut next_index = inner.index.clone();
        let entry = next_index
            .slots
            .entry(slot.into())
            .or_default();
        entry.generation = next.generation;
        entry.updated_at = now_millis();
        next_index.last_active = Some(slot.into());
        if let Some(disk) = &self.disk {
            let _guard = disk.lock().map_err(|_| TaskListError::State)?;
            disk.write_slot(&next).map_err(|_| TaskListError::State)?;
            disk.write_index(&next_index)
                .map_err(|_| TaskListError::State)?;
        }
        let view = next.view();
        inner.index = next_index;
        inner.slots.insert(
            slot.into(),
            SlotRuntime {
                generation: next.generation,
                list: Some(next),
            },
        );
        Ok(view)
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, StoreInner>, TaskListError> {
        self.inner.lock().map_err(|_| TaskListError::State)
    }
}

impl StoreInner {
    fn ensure_slot(&mut self, slot: &str) -> Result<(), TaskListError> {
        if !valid_conversation(slot) {
            return Err(TaskListError::Invalid(
                "conversation must be nonempty and at most 256 bytes".into(),
            ));
        }
        if !self.index.slots.contains_key(slot) {
            if self.index.slots.len() >= MAX_SLOTS {
                return Err(TaskListError::Invalid(
                    "task list conversation limit reached".into(),
                ));
            }
            self.index
                .slots
                .insert(slot.into(), IndexSlot::default());
        }
        let generation = self
            .index
            .slots
            .get(slot)
            .map_or(0, |entry| entry.generation);
        self.slots.entry(slot.into()).or_insert(SlotRuntime {
            generation,
            list: None,
        });
        Ok(())
    }

    fn load_slot(
        &mut self,
        slot: &str,
        disk: Option<&DiskStore>,
    ) -> Result<(), TaskListError> {
        self.ensure_slot(slot)?;
        let generation = self
            .index
            .slots
            .get(slot)
            .map_or(0, |entry| entry.generation);
        let runtime = self
            .slots
            .get_mut(slot)
            .ok_or(TaskListError::State)?;
        if runtime.generation != generation {
            runtime.generation = generation;
            runtime.list = None;
        }
        if runtime.list.is_some() {
            return Ok(());
        }
        let mut list = match disk {
            Some(disk) => disk
                .read_slot(slot, generation)
                .map_err(|_| TaskListError::State)?
                .unwrap_or_else(|| TaskListState::new(slot, generation)),
            None => TaskListState::new(slot, generation),
        };
        list.validate(slot, generation)
            .map_err(TaskListError::Invalid)?;
        list.normalize();
        runtime.list = Some(list);
        Ok(())
    }
}

struct DiskStore {
    base: PathBuf,
    lock: Mutex<Option<Arc<File>>>,
}

impl DiskStore {
    fn new(base: PathBuf) -> Self {
        Self {
            base,
            lock: Mutex::new(None),
        }
    }

    fn dir(&self) -> PathBuf {
        self.base.join("task-lists")
    }

    fn existing_dir(&self) -> Result<Option<PathBuf>, String> {
        let dir = self.dir();
        match fs::symlink_metadata(&dir) {
            Ok(metadata) => {
                if !metadata.is_dir() || metadata.file_type().is_symlink() {
                    return Err("task list directory is not a plain directory".into());
                }
                #[cfg(unix)]
                {
                    let uid = effective_uid();
                    if metadata.uid() != uid || metadata.mode() & 0o7777 != 0o700 {
                        return Err(
                            "task list directory must be owned by this user with mode 0700".into(),
                        );
                    }
                }
                Ok(Some(dir))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err("could not inspect the task list state directory".into()),
        }
    }

    fn ensure_dir(&self) -> Result<PathBuf, String> {
        if let Some(dir) = self.existing_dir()? {
            return Ok(dir);
        }
        let dir = self.dir();
        fs::create_dir_all(&self.base)
            .map_err(|_| "could not create the task list state directory".to_string())?;
        #[cfg(unix)]
        let mut builder = DirBuilder::new();
        #[cfg(not(unix))]
        let builder = DirBuilder::new();
        #[cfg(unix)]
        {
            builder.mode(0o700);
        }
        match builder.create(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err("could not create the task list state directory".into()),
        }
        self.existing_dir()?
            .ok_or_else(|| "could not create the task list state directory".to_string())
    }

    fn load_index(&self) -> Result<Option<IndexFile>, String> {
        if self.existing_dir()?.is_none() {
            return Ok(None);
        }
        let path = self.dir().join("index.json");
        match read_limited(&path, INDEX_LIMIT_BYTES) {
            Ok(Some(bytes)) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|_| "task list index is not valid JSON".into()),
            Ok(None) => Ok(None),
            Err(_) => Err("could not read the task list index".into()),
        }
    }

    fn write_index(&self, index: &IndexFile) -> Result<(), String> {
        let dir = self.ensure_dir()?;
        let bytes = serde_json::to_vec_pretty(index)
            .map_err(|_| "could not encode the task list index".to_string())?;
        write_atomic(&dir.join("index.json"), &bytes)
    }

    fn read_slot(&self, slot: &str, generation: u64) -> Result<Option<TaskListState>, String> {
        if self.existing_dir()?.is_none() {
            return Ok(None);
        }
        let path = self.dir().join(list_file_name(slot, generation));
        match read_limited(&path, LIST_LIMIT_BYTES) {
            Ok(Some(bytes)) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|_| "task list file is not valid JSON".into()),
            Ok(None) => Ok(None),
            Err(_) => Err("could not read the task list file".into()),
        }
    }

    fn write_slot(&self, state: &TaskListState) -> Result<(), String> {
        let dir = self.ensure_dir()?;
        let bytes = serde_json::to_vec_pretty(state)
            .map_err(|_| "could not encode the task list".to_string())?;
        write_atomic(&dir.join(list_file_name(&state.slot, state.generation)), &bytes)
    }

    fn lock(&self) -> Result<FileGuard, String> {
        let file = {
            let mut guard = self
                .lock
                .lock()
                .map_err(|_| "task list lock is unavailable".to_string())?;
            if guard.is_none() {
                let dir = self.ensure_dir()?;
                let path = dir.join("store.lock");
                let mut options = OpenOptions::new();
                options.read(true).write(true).create(true);
                #[cfg(unix)]
                options.mode(0o600);
                let file = options
                    .open(&path)
                    .map_err(|_| "could not open the task list lock".to_string())?;
                #[cfg(unix)]
                {
                    let metadata = file
                        .metadata()
                        .map_err(|_| "could not inspect the task list lock".to_string())?;
                    if metadata.uid() != effective_uid()
                        || metadata.mode() & 0o7777 != 0o600
                        || !metadata.is_file()
                    {
                        return Err(
                            "task list lock must be an owned mode-0600 regular file".into(),
                        );
                    }
                }
                *guard = Some(Arc::new(file));
            }
            guard
                .clone()
                .ok_or_else(|| "task list lock is unavailable".to_string())?
        };
        let deadline = Instant::now() + LOCK_WAIT;
        loop {
            match file.try_lock_exclusive() {
                Ok(()) => return Ok(FileGuard { file }),
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return Err("task list state is busy".into()),
            }
        }
    }
}

struct FileGuard {
    file: Arc<File>,
}

impl Drop for FileGuard {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&*self.file);
    }
}

fn list_file_name(slot: &str, generation: u64) -> String {
    format!("{}-{:016x}-g{generation}.json", slug(slot), fnv1a64(slot))
}

fn slug(slot: &str) -> String {
    let mut text = String::new();
    for character in slot.chars().take(32) {
        if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
            text.push(character);
        } else {
            text.push('_');
        }
    }
    if text.is_empty() {
        text.push('_');
    }
    text
}

fn fnv1a64(value: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

#[cfg(unix)]
fn effective_uid() -> u32 {
    // `/proc` is not portable (macOS), so ask the filesystem for the owner of a marker.
    // The directory itself has already been created by this process; its owner is the
    // effective UID. This is only used for equality checks, never for authorization
    // against a different user.
    let marker = std::env::temp_dir().join(format!(
        ".lll-task-list-uid-{}-{:016x}",
        std::process::id(),
        fastrand::u64(..)
    ));
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&marker)
    {
        Ok(file) => {
            let uid = file.metadata().map(|metadata| metadata.uid()).unwrap_or(0);
            let _ = fs::remove_file(&marker);
            uid
        }
        Err(_) => 0,
    }
}

fn read_limited(path: &Path, limit: u64) -> Result<Option<Vec<u8>>, std::io::Error> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "task list file is too large, a symlink, or not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    let file = File::open(path)?;
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "task list file exceeds its limit",
        ));
    }
    Ok(Some(bytes))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "task list path has no parent".to_string())?;
    let temporary = parent.join(format!(
        ".tmp-{}-{:016x}",
        std::process::id(),
        fastrand::u64(..)
    ));
    let result = (|| -> Result<(), String> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options
            .open(&temporary)
            .map_err(|_| "could not create a task list file".to_string())?;
        file.write_all(bytes)
            .map_err(|_| "could not write a task list file".to_string())?;
        file.sync_all()
            .map_err(|_| "could not sync a task list file".to_string())?;
        drop(file);
        #[cfg(windows)]
        {
            if path.exists() {
                fs::remove_file(path)
                    .map_err(|_| "could not replace a task list file".to_string())?;
            }
        }
        fs::rename(&temporary, path)
            .map_err(|_| "could not install a task list file".to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "lll-task-list-{}-{:016x}",
                std::process::id(),
                fastrand::u64(..)
            ));
            fs::create_dir_all(&path).unwrap();
            #[cfg(unix)]
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn condition(tool: &str, status: ConditionStatus, needle: &str, min: u32) -> ToolCondition {
        ToolCondition {
            tool: tool.into(),
            status,
            output_contains: (!needle.is_empty()).then(|| needle.into()),
            min_count: min,
        }
    }

    fn draft(id: &str, content: &str, status: TaskStatus, completion: CompletionSpec) -> TaskDraft {
        TaskDraft {
            id: id.into(),
            content: content.into(),
            status,
            completion,
        }
    }

    fn manual(id: &str, content: &str, status: TaskStatus) -> TaskDraft {
        draft(id, content, status, CompletionSpec::manual())
    }

    fn auto(id: &str, content: &str, criterion: Criterion) -> TaskDraft {
        draft(
            id,
            content,
            TaskStatus::InProgress,
            CompletionSpec::auto(criterion),
        )
    }

    #[test]
    fn status_names_round_trip_and_reject_unknown_values() {
        for status in [
            TaskStatus::Waiting,
            TaskStatus::InProgress,
            TaskStatus::Completed,
            TaskStatus::Cancelled,
        ] {
            let encoded = serde_json::to_string(&status).unwrap();
            let decoded: TaskStatus = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, status);
            assert_eq!(TaskStatus::parse(status.as_str()), Some(status));
        }
        assert_eq!(TaskStatus::parse("done"), None);
        assert!(serde_json::from_str::<TaskStatus>("\"in-progress\"").is_err());
    }

    #[test]
    fn update_requires_the_current_revision_and_preserves_the_old_view() {
        let store = TaskListStore::memory();
        let first = store
            .update(
                "conversation",
                0,
                vec![manual("a", "first", TaskStatus::Waiting)],
                None,
            )
            .unwrap();
        assert_eq!(first.revision, 1);

        let conflict = store
            .update(
                "conversation",
                0,
                vec![manual("b", "stale", TaskStatus::Waiting)],
                None,
            )
            .unwrap_err();
        let TaskListError::Conflict(view) = conflict else {
            panic!("expected a revision conflict");
        };
        assert_eq!(view.revision, 1);
        assert_eq!(view.tasks[0].id, "a");

        let second = store
            .update(
                "conversation",
                1,
                vec![
                    manual("a", "first", TaskStatus::Completed),
                    manual("b", "second", TaskStatus::Waiting),
                ],
                Some(7),
            )
            .unwrap();
        assert_eq!(second.revision, 2);
        assert_eq!(second.reminder_every_rounds, 7);
        assert_eq!(second.counts.completed, 1);
        assert_eq!(second.counts.waiting, 1);
    }

    #[test]
    fn only_in_progress_tasks_are_reminded_and_terminal_lists_stop() {
        let store = TaskListStore::memory();
        store
            .update(
                "conversation",
                0,
                vec![
                    manual("a", "waiting", TaskStatus::Waiting),
                    manual("b", "running", TaskStatus::InProgress),
                    manual("c", "done", TaskStatus::Completed),
                    manual("d", "cancel", TaskStatus::Cancelled),
                ],
                None,
            )
            .unwrap();
        let reminder = store.reminder("conversation").unwrap().unwrap();
        assert!(reminder.content.contains("[b] running"));
        assert!(!reminder.content.contains("[a] waiting"));
        assert!(!reminder.content.contains("[c] done"));
        assert!(!reminder.content.contains("[d] cancel"));

        store
            .set_status("conversation", "b", TaskStatus::Completed)
            .unwrap();
        assert!(store.reminder("conversation").unwrap().is_none());
        assert!(store
            .set_status("conversation", "a", TaskStatus::InProgress)
            .unwrap()
            .tasks
            .iter()
            .any(|task| task.id == "a" && task.status == TaskStatus::InProgress));
    }

    #[test]
    fn a_manual_status_change_wins_over_an_automatic_criterion() {
        let store = TaskListStore::memory();
        store
            .update(
                "conversation",
                0,
                vec![auto(
                    "build",
                    "build it",
                    Criterion::all(vec![condition(
                        "shell",
                        ConditionStatus::Ok,
                        "ok",
                        1,
                    )]),
                )],
                None,
            )
            .unwrap();
        store
            .set_status("conversation", "build", TaskStatus::Cancelled)
            .unwrap();
        let batch = store
            .observe_tool_results(
                "conversation",
                &[ToolObservation {
                    tool: "shell".into(),
                    ok: true,
                    content: "ok".into(),
                }],
            )
            .unwrap();
        assert!(batch.is_none());
        assert_eq!(
            store.view("conversation").unwrap().tasks[0].status,
            TaskStatus::Cancelled
        );
    }

    #[test]
    fn automatic_all_and_any_criteria_use_min_counts_and_substrings() {
        let store = TaskListStore::memory();
        store
            .update(
                "conversation",
                0,
                vec![
                    auto(
                        "all",
                        "two successful checks",
                        Criterion::all(vec![condition(
                            "shell",
                            ConditionStatus::Ok,
                            "test result: ok",
                            2,
                        )]),
                    ),
                    auto(
                        "any",
                        "either branch",
                        Criterion::any(vec![
                            condition("shell", ConditionStatus::Error, "boom", 1),
                            condition("browser", ConditionStatus::Ok, "rendered", 1),
                        ]),
                    ),
                ],
                None,
            )
            .unwrap();

        let first = store
            .observe_tool_results(
                "conversation",
                &[ToolObservation {
                    tool: "shell".into(),
                    ok: true,
                    content: "test result: ok".into(),
                }],
            )
            .unwrap();
        assert!(first.is_none());

        let second = store
            .observe_tool_results(
                "conversation",
                &[ToolObservation {
                    tool: "shell".into(),
                    ok: true,
                    content: "test result: ok (again)".into(),
                }],
            )
            .unwrap()
            .unwrap();
        assert_eq!(second.tasks.len(), 1);
        assert_eq!(second.tasks[0].id, "all");
        assert_eq!(second.revision, 2);

        let third = store
            .observe_tool_results(
                "conversation",
                &[ToolObservation {
                    tool: "browser".into(),
                    ok: true,
                    content: "page rendered".into(),
                }],
            )
            .unwrap()
            .unwrap();
        assert_eq!(third.tasks.len(), 1);
        assert_eq!(third.tasks[0].id, "any");
        assert!(store.reminder("conversation").unwrap().is_none());
    }

    #[test]
    fn automatic_tasks_only_count_after_they_enter_progress() {
        let store = TaskListStore::memory();
        store
            .update(
                "conversation",
                0,
                vec![draft(
                    "later",
                    "later",
                    TaskStatus::Waiting,
                    CompletionSpec::auto(Criterion::all(vec![condition(
                        "shell",
                        ConditionStatus::Ok,
                        "",
                        1,
                    )])),
                )],
                None,
            )
            .unwrap();
        assert!(store
            .observe_tool_results(
                "conversation",
                &[ToolObservation {
                    tool: "shell".into(),
                    ok: true,
                    content: "done".into(),
                }],
            )
            .unwrap()
            .is_none());
        store
            .set_status("conversation", "later", TaskStatus::InProgress)
            .unwrap();
        assert!(store
            .observe_tool_results(
                "conversation",
                &[ToolObservation {
                    tool: "shell".into(),
                    ok: true,
                    content: "done".into(),
                }],
            )
            .unwrap()
            .is_some());
        assert_eq!(
            store.view("conversation").unwrap().tasks[0].status,
            TaskStatus::Completed
        );
    }

    #[test]
    fn persistence_survives_reopen_and_reroll_keeps_the_old_generation() {
        let temp = Temp::new();
        let slot = "cli/main";
        let first = {
            let store = TaskListStore::open(&temp.0).unwrap();
            store
                .update(
                    slot,
                    0,
                    vec![auto(
                        "x",
                        "work",
                        Criterion::all(vec![condition("echo", ConditionStatus::Ok, "", 1)]),
                    )],
                    Some(4),
                )
                .unwrap()
        };
        assert_eq!(store_generation(&temp.0, slot), 0);

        let reopened = TaskListStore::open(&temp.0).unwrap();
        let view = reopened.view(slot).unwrap();
        assert_eq!(view.revision, first.revision);
        assert_eq!(view.reminder_every_rounds, 4);
        assert_eq!(view.tasks[0].id, "x");

        let generation = reopened.advance_generation(slot).unwrap();
        assert_eq!(generation, 1);
        let empty = reopened.view(slot).unwrap();
        assert_eq!(empty.generation, 1);
        assert_eq!(empty.revision, 0);
        assert!(empty.tasks.is_empty());

        let directory = temp.0.join("task-lists");
        let old = directory.join(list_file_name(slot, 0));
        assert!(old.is_file(), "the previous generation must remain on disk");
        #[cfg(unix)]
        {
            assert_eq!(fs::metadata(&old).unwrap().mode() & 0o777, 0o600);
            assert_eq!(
                fs::metadata(&directory).unwrap().mode() & 0o777,
                0o700
            );
        }
    }

    fn store_generation(base: &Path, slot: &str) -> u64 {
        TaskListStore::open(base)
            .unwrap()
            .clock(slot)
            .unwrap()
            .generation
    }

    #[test]
    fn duplicate_ids_and_invalid_criteria_are_rejected_without_mutating_state() {
        let store = TaskListStore::memory();
        let error = store
            .update(
                "conversation",
                0,
                vec![
                    manual("same", "one", TaskStatus::Waiting),
                    manual("same", "two", TaskStatus::Waiting),
                ],
                None,
            )
            .unwrap_err();
        assert!(error.to_string().contains("duplicate task id"));

        let error = store
            .update(
                "conversation",
                0,
                vec![draft(
                    "bad",
                    "bad",
                    TaskStatus::InProgress,
                    CompletionSpec {
                        mode: CompletionMode::Auto,
                        criterion: None,
                    },
                )],
                None,
            )
            .unwrap_err();
        assert!(error.to_string().contains("requires a criterion"));
        assert_eq!(store.view("conversation").unwrap().revision, 0);
    }

    #[test]
    fn user_mutations_bump_revision_and_can_be_read_back() {
        let store = TaskListStore::memory();
        let view = store
            .add("conversation", None, "user task", TaskStatus::Waiting)
            .unwrap();
        assert_eq!(view.tasks[0].id, "task-1");
        let view = store
            .set_status("conversation", "task-1", TaskStatus::InProgress)
            .unwrap();
        assert_eq!(view.counts.in_progress, 1);
        let view = store
            .remove("conversation", "task-1")
            .unwrap();
        assert!(view.tasks.is_empty());
        assert!(store.remove("conversation", "missing").is_err());
    }

    #[test]
    fn automatic_completion_does_not_bump_revision_until_a_status_changes() {
        let store = TaskListStore::memory();
        store
            .update(
                "conversation",
                0,
                vec![auto(
                    "x",
                    "needs two",
                    Criterion::all(vec![condition("echo", ConditionStatus::Ok, "", 2)]),
                )],
                None,
            )
            .unwrap();
        let view = store
            .observe_tool_results(
                "conversation",
                &[ToolObservation {
                    tool: "echo".into(),
                    ok: true,
                    content: "one".into(),
                }],
            )
            .unwrap();
        assert!(view.is_none());
        assert_eq!(store.clock("conversation").unwrap().revision, 1);
        let batch = store
            .observe_tool_results(
                "conversation",
                &[ToolObservation {
                    tool: "echo".into(),
                    ok: true,
                    content: "two".into(),
                }],
            )
            .unwrap()
            .unwrap();
        assert_eq!(batch.revision, 2);
    }

    #[test]
    fn reminder_interval_is_bounded_and_zero_is_valid() {
        let store = TaskListStore::memory();
        store
            .add("conversation", None, "x", TaskStatus::Waiting)
            .unwrap();
        let view = store.set_reminder("conversation", 0).unwrap();
        assert_eq!(view.reminder_every_rounds, 0);
        assert!(store.set_reminder("conversation", 1001).is_err());
    }
}

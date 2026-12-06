//! Task-list tool, reminder and automatic-completion behavior through a real loop.
//!
//! The model is a scripted client; tool execution, prompt assembly and the inbox are
//! the production implementations.

use lll_agent_loop::model::{
    FunctionCall, Message, ModelClient, ModelCompletion, ModelContext, ModelFailure, Reply,
    ToolCall, Usage,
};
use lll_agent_loop::task_list::{TaskStatus, TaskListStore};
use lll_agent_loop::tools::{EchoTool, UpdateTaskListTool};
use lll_agent_loop::{AgentConfig, GenericAgent, RunStatus};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

struct RecordingModel {
    replies: Mutex<VecDeque<Reply>>,
    prompts: Arc<Mutex<Vec<Vec<Message>>>>,
}

impl RecordingModel {
    fn new(replies: Vec<Reply>) -> (Self, Arc<Mutex<Vec<Vec<Message>>>>) {
        let prompts = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                replies: Mutex::new(VecDeque::from(replies)),
                prompts: prompts.clone(),
            },
            prompts,
        )
    }
}

impl ModelClient for RecordingModel {
    fn complete(
        &self,
        messages: &[Message],
        _tools: &[Value],
        _config: &AgentConfig,
    ) -> Result<Reply, ModelFailure> {
        self.prompts
            .lock()
            .expect("prompt log poisoned")
            .push(messages.to_vec());
        self.replies
            .lock()
            .expect("reply script poisoned")
            .pop_front()
            .ok_or_else(|| {
                ModelFailure::new(
                    lll_agent_loop::ModelFailureKind::Fatal,
                    "no scripted reply remains",
                )
            })
    }

    fn complete_with_context(
        &self,
        messages: &[Message],
        tools: &[Value],
        config: &AgentConfig,
        _context: &ModelContext<'_>,
    ) -> Result<ModelCompletion, ModelFailure> {
        self.complete(messages, tools, config)
            .map(|reply| ModelCompletion::new(reply, 0))
    }
}

fn call(id: &str, name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        kind: "function".into(),
        function: FunctionCall {
            name: name.into(),
            arguments: serde_json::to_string(&arguments).unwrap(),
        },
    }
}

fn reply_calls(id: &str, name: &str, arguments: Value) -> Reply {
    Reply {
        message: Message::assistant_calls(None, vec![call(id, name, arguments)]),
        usage: Usage::default(),
    }
}

fn reply_text(text: &str) -> Reply {
    Reply {
        message: Message::assistant(text),
        usage: Usage::default(),
    }
}

fn agent(replies: Vec<Reply>) -> (GenericAgent, Arc<Mutex<Vec<Vec<Message>>>>) {
    let (model, prompts) = RecordingModel::new(replies);
    let agent = GenericAgent::builder(AgentConfig {
        max_steps: 12,
        ..AgentConfig::default()
    })
    .model(Arc::new(model))
    .register(EchoTool)
    .register(UpdateTaskListTool)
    .session("session")
    .agent("main")
    .build()
    .unwrap();
    // The builder owns the loop; return it without consuming the agent.
    (agent, prompts)
}

fn update_args(tasks: Value, remind_every: Option<u32>) -> Value {
    let mut value = json!({"revision": 0, "tasks": tasks});
    if let Some(every) = remind_every {
        value["remind_every"] = json!(every);
    }
    value
}

fn automatic_task() -> Value {
    json!([{
        "id": "work",
        "content": "produce the world",
        "status": "in_progress",
        "completion": {
            "mode": "auto",
            "criterion": {
                "all": [{
                    "tool": "echo",
                    "status": "ok",
                    "output_contains": "world"
                }]
            }
        }
    }])
}

#[test]
fn automatic_completion_notice_arrives_after_the_tool_result() {
    let (mut agent, prompts) = agent(vec![
        reply_calls(
            "update-1",
            "update_task_list",
            update_args(automatic_task(), Some(1)),
        ),
        reply_calls("echo-1", "echo", json!({"text": "world"})),
        reply_text("done"),
    ]);

    let result = agent.run(Some("plan"));
    assert_eq!(result.status, RunStatus::Completed, "{:?}", result.error);

    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 3);
    let final_prompt = &prompts[2];
    let echo_position = final_prompt
        .iter()
        .position(|message| {
            message.role == lll_agent_loop::Role::Tool
                && message.tool_call_id.as_deref() == Some("echo-1")
        })
        .expect("echo tool result must be in the final prompt");
    let notice_position = final_prompt
        .iter()
        .position(|message| {
            message
                .text()
                .contains("auto-completed by criterion")
                && message.text().contains("[work]")
        })
        .expect("automatic completion notice must be in the final prompt");
    assert!(
        notice_position > echo_position,
        "the low-priority notice must follow the tool result"
    );

    let view = agent
        .runtime()
        .task_lists()
        .view(agent.agent().task_slot())
        .unwrap();
    assert_eq!(view.tasks[0].status, TaskStatus::Completed);
    assert_eq!(view.counts.completed, 1);
}

#[test]
fn reminders_repeat_only_in_progress_tasks() {
    let (mut agent, prompts) = agent(vec![
        reply_calls(
            "update-1",
            "update_task_list",
            update_args(
                json!([
                    {"id": "running", "content": "keep going", "status": "in_progress"},
                    {"id": "later", "content": "not started", "status": "waiting"}
                ]),
                Some(1),
            ),
        ),
        reply_calls("echo-1", "echo", json!({"text": "a"})),
        reply_calls("echo-2", "echo", json!({"text": "b"})),
        reply_text("done"),
    ]);

    assert_eq!(agent.run(Some("plan")).status, RunStatus::Completed);

    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 4);
    // The first request precedes the list, so it cannot contain a reminder.
    assert!(!prompts[0]
        .iter()
        .any(|message| message.text().contains("[task list reminder]")));
    for prompt in &prompts[1..3] {
        let reminder = prompt
            .iter()
            .find(|message| message.text().contains("[task list reminder]"))
            .expect("a reminder is due after each model step");
        assert!(reminder.text().contains("[running] keep going"));
        assert!(!reminder.text().contains("[later]"));
        assert!(!reminder.text().contains("not started"));
    }
    drop(prompts);

    let view = agent
        .runtime()
        .task_lists()
        .view(agent.agent().task_slot())
        .unwrap();
    assert_eq!(
        view.tasks
            .iter()
            .find(|task| task.id == "running")
            .unwrap()
            .status,
        TaskStatus::InProgress
    );
}

#[test]
fn a_revision_conflict_does_not_overwrite_a_user_status() {
    let (mut agent, _prompts) = agent(vec![
        reply_calls(
            "update-1",
            "update_task_list",
            update_args(
                json!([
                    {"id": "one", "content": "one", "status": "in_progress"}
                ]),
                None,
            ),
        ),
        reply_text("done"),
    ]);
    assert_eq!(agent.run(Some("plan")).status, RunStatus::Completed);

    let slot = agent.agent().task_slot().to_string();
    let store = agent.runtime().task_lists().clone();
    let before = store.view(&slot).unwrap();
    store.set_status(&slot, "one", TaskStatus::Cancelled).unwrap();

    // A stale full replacement must fail with the current view, not resurrect the task.
    let stale = store
        .update(
            &slot,
            before.revision,
            vec![lll_agent_loop::task_list::TaskDraft {
                id: "one".into(),
                content: "one".into(),
                status: TaskStatus::InProgress,
                completion: Default::default(),
            }],
            None,
        )
        .unwrap_err();
    assert!(matches!(
        stale,
        lll_agent_loop::task_list::TaskListError::Conflict(_)
    ));
    assert_eq!(store.view(&slot).unwrap().tasks[0].status, TaskStatus::Cancelled);
}

#[test]
fn a_memory_store_is_the_default_and_does_not_need_a_state_directory() {
    let store = TaskListStore::memory();
    let view = store
        .add("conversation", None, "work", TaskStatus::Waiting)
        .unwrap();
    assert_eq!(view.tasks[0].id, "task-1");
    assert_eq!(view.revision, 1);
}

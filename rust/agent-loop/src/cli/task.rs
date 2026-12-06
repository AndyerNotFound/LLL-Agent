//! `lll-agent task` and `lll-agent conversation reroll`.
//!
//! A running daemon owns the live task lists, so these commands use IPC when a socket
//! exists. Without a daemon they operate on the same on-disk store directly. The
//! fallback is intentionally only for an absent socket: an existing but refusing or
//! unsafe socket is an error, because a split writer would make one conversation's
//! revision history depend on which process touched it last.

use super::args::{ConversationArgs, TaskArgs, TaskCliAction};
use super::daemon;
use super::factory;
use super::protocol::{Request, Response};
use lll_agent_loop::task_list::{
    default_state_dir, TaskAction, TaskListStore, TaskListView, TaskRequest, TaskStatus,
};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

const IPC_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Deserialize, Serialize)]
struct RerollView {
    conversation: String,
    generation: u64,
}

pub(super) fn run(args: TaskArgs, output: &mut impl Write) -> Result<(), String> {
    let request = request_for(&args.action);
    if !args.local {
        if let Some(response) = daemon::exchange_optional(
            args.socket.clone(),
            &Request::Task {
                conversation: args.conversation.clone(),
                request: request.clone(),
            },
            IPC_TIMEOUT,
        )? {
            let view = task_view(response)?;
            return print_view(&view, args.json, output);
        }
    }
    let store = open_store(args.state_dir.clone())?;
    let slot = match args.conversation.clone() {
        Some(slot) => slot,
        None => store
            .last_active()
            .ok_or("no active task list; pass --conversation or create one")?,
    };
    let view = local_action(&store, &slot, request)?;
    print_view(&view, args.json, output)
}

pub(super) fn run_conversation(
    args: ConversationArgs,
    output: &mut impl Write,
) -> Result<(), String> {
    if !args.local {
        if let Some(response) = daemon::exchange_optional(
            args.socket.clone(),
            &Request::ConversationReroll {
                conversation: args.conversation.clone(),
            },
            IPC_TIMEOUT,
        )? {
            let view = reroll_view(response)?;
            return print_reroll(&view, args.json, output);
        }
    }
    let store = open_store(args.state_dir.clone())?;
    let slot = args
        .conversation
        .unwrap_or_else(|| factory::CONVERSATION.to_string());
    let generation = store
        .advance_generation(&slot)
        .map_err(|_| "could not reroll the task list".to_string())?;
    print_reroll(
        &RerollView {
            conversation: slot,
            generation,
        },
        args.json,
        output,
    )
}

fn request_for(action: &TaskCliAction) -> TaskRequest {
    match action {
        TaskCliAction::List => TaskRequest {
            action: TaskAction::List,
            id: None,
            content: None,
            status: None,
            every_rounds: None,
        },
        TaskCliAction::Add {
            id,
            content,
            status,
        } => TaskRequest {
            action: TaskAction::Add,
            id: id.clone(),
            content: Some(content.clone()),
            status: Some(*status),
            every_rounds: None,
        },
        TaskCliAction::SetStatus { id, status } => TaskRequest {
            action: TaskAction::SetStatus,
            id: Some(id.clone()),
            content: None,
            status: Some(*status),
            every_rounds: None,
        },
        TaskCliAction::Remove { id } => TaskRequest {
            action: TaskAction::Remove,
            id: Some(id.clone()),
            content: None,
            status: None,
            every_rounds: None,
        },
        TaskCliAction::SetReminder { every } => TaskRequest {
            action: TaskAction::SetReminder,
            id: None,
            content: None,
            status: None,
            every_rounds: Some(*every),
        },
    }
}

fn local_action(
    store: &TaskListStore,
    slot: &str,
    request: TaskRequest,
) -> Result<TaskListView, String> {
    request
        .validate()
        .map_err(|_| "invalid task request".to_string())?;
    let result = match request.action {
        TaskAction::List => store.view(slot),
        TaskAction::Add => store.add(
            slot,
            request.id,
            request.content.unwrap_or_default(),
            request.status.unwrap_or(TaskStatus::Waiting),
        ),
        TaskAction::SetStatus => store.set_status(
            slot,
            request.id.as_deref().unwrap_or_default(),
            request.status.unwrap_or(TaskStatus::Waiting),
        ),
        TaskAction::Remove => store.remove(slot, request.id.as_deref().unwrap_or_default()),
        TaskAction::SetReminder => {
            store.set_reminder(slot, request.every_rounds.unwrap_or_default())
        }
    };
    result.map_err(|error| error.to_string())
}

fn open_store(state_dir: Option<PathBuf>) -> Result<TaskListStore, String> {
    let base = match state_dir {
        Some(path) => path,
        None => default_state_dir()?,
    };
    TaskListStore::open(base).map_err(|_| "could not open the task list state".to_string())
}

fn task_view(response: Response) -> Result<TaskListView, String> {
    check_response(&response)?;
    response
        .result
        .ok_or_else(|| "daemon returned no task list".to_string())
        .and_then(|value| {
            serde_json::from_value(value).map_err(|_| "invalid task list reply".to_string())
        })
}

fn reroll_view(response: Response) -> Result<RerollView, String> {
    check_response(&response)?;
    response
        .result
        .ok_or_else(|| "daemon returned no reroll result".to_string())
        .and_then(|value| {
            serde_json::from_value(value).map_err(|_| "invalid reroll reply".to_string())
        })
}

fn check_response(response: &Response) -> Result<(), String> {
    if response.ok {
        return Ok(());
    }
    Err(response
        .error
        .clone()
        .unwrap_or_else(|| "daemon operation did not succeed".to_string()))
}

fn print_view(view: &TaskListView, json: bool, output: &mut impl Write) -> Result<(), String> {
    if json {
        serde_json::to_writer_pretty(&mut *output, view)
            .map_err(|_| "could not write the task list".to_string())?;
        output
            .write_all(b"\n")
            .map_err(|_| "could not write to stdout".to_string())
    } else {
        output
            .write_all(view.render_human().as_bytes())
            .and_then(|()| output.write_all(b"\n"))
            .map_err(|_| "could not write to stdout".to_string())
    }
}

fn print_reroll(view: &RerollView, json: bool, output: &mut impl Write) -> Result<(), String> {
    if json {
        serde_json::to_writer_pretty(&mut *output, view)
            .map_err(|_| "could not write the reroll result".to_string())?;
        output
            .write_all(b"\n")
            .map_err(|_| "could not write to stdout".to_string())
    } else {
        writeln!(
            output,
            "conversation {} · generation {}",
            view.conversation, view.generation
        )
        .map_err(|_| "could not write to stdout".to_string())
    }
}

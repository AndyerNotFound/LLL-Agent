use super::{
    conversation_value, path_value, text_value, unique, Arguments, Command, ConversationArgs,
    TaskArgs, TaskCliAction,
};
use lll_agent_loop::task_list::TaskStatus;
use std::collections::BTreeSet;

#[derive(Default)]
struct Common {
    socket: Option<std::path::PathBuf>,
    state_dir: Option<std::path::PathBuf>,
    conversation: Option<String>,
    json: bool,
    local: bool,
}

pub(super) fn parse_task(mut args: Arguments) -> Result<Command, &'static str> {
    let operation = text_value(&mut args)?;
    if !matches!(
        operation.as_str(),
        "list" | "add" | "status" | "remove" | "remind"
    ) {
        return Err("expected task list, add, status, remove, or remind");
    }
    let mut common = Common::default();
    let mut seen = BTreeSet::new();
    let mut content = None;
    let mut id = None;
    let mut status = None;
    let mut positionals = Vec::new();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--socket") => {
                unique(&mut seen, "socket")?;
                common.socket = Some(path_value(&mut args)?);
            }
            Some("--state-dir") => {
                unique(&mut seen, "state-dir")?;
                common.state_dir = Some(path_value(&mut args)?);
            }
            Some("--conversation") => {
                unique(&mut seen, "conversation")?;
                common.conversation = Some(conversation_value(&mut args)?);
            }
            Some("--json") => {
                unique(&mut seen, "json")?;
                common.json = true;
            }
            Some("--local") => {
                unique(&mut seen, "local")?;
                common.local = true;
            }
            Some("--content") if operation == "add" => {
                unique(&mut seen, "content")?;
                content = Some(text_value(&mut args)?);
            }
            Some("--id") if operation == "add" => {
                unique(&mut seen, "id")?;
                id = Some(text_value(&mut args)?);
            }
            Some("--status") if operation == "add" => {
                unique(&mut seen, "status")?;
                status = Some(parse_status(&text_value(&mut args)?)?);
            }
            Some(value) if value.starts_with('-') => return Err("unrecognized option"),
            _ => positionals.push(
                arg.into_string()
                    .map_err(|_| "argument must be UTF-8")?,
            ),
        }
    }

    let action = match operation.as_str() {
        "list" => {
            if !positionals.is_empty() || id.is_some() || content.is_some() || status.is_some() {
                return Err("task list accepts no positional arguments");
            }
            TaskCliAction::List
        }
        "add" => {
            if !positionals.is_empty() {
                return Err("task add accepts no positional arguments");
            }
            let content = content.ok_or("task add requires --content TEXT")?;
            if content.trim().is_empty() {
                return Err("task content must be nonempty");
            }
            TaskCliAction::Add {
                id,
                content,
                status: status.unwrap_or(TaskStatus::Waiting),
            }
        }
        "status" => {
            if positionals.len() != 2 || id.is_some() || status.is_some() || content.is_some() {
                return Err("task status requires ID and STATE");
            }
            TaskCliAction::SetStatus {
                id: positionals.remove(0),
                status: parse_status(&positionals.remove(0))?,
            }
        }
        "remove" => {
            if positionals.len() != 1 || id.is_some() || status.is_some() || content.is_some() {
                return Err("task remove requires exactly one ID");
            }
            TaskCliAction::Remove {
                id: positionals.remove(0),
            }
        }
        _ => {
            if positionals.len() != 1 || id.is_some() || status.is_some() || content.is_some() {
                return Err("task remind requires N or off");
            }
            let value = positionals.remove(0);
            let every = if value == "off" {
                0
            } else {
                value
                    .parse::<u32>()
                    .map_err(|_| "task remind requires an integer or off")?
            };
            if every > 1000 {
                return Err("task reminder interval must be between 0 and 1000");
            }
            TaskCliAction::SetReminder { every }
        }
    };

    Ok(Command::Task(TaskArgs {
        socket: common.socket,
        state_dir: common.state_dir,
        conversation: common.conversation,
        json: common.json,
        local: common.local,
        action,
    }))
}

pub(super) fn parse_conversation(mut args: Arguments) -> Result<Command, &'static str> {
    let operation = text_value(&mut args)?;
    if operation != "reroll" {
        return Err("expected conversation reroll");
    }
    let mut common = Common::default();
    let mut seen = BTreeSet::new();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--socket") => {
                unique(&mut seen, "socket")?;
                common.socket = Some(path_value(&mut args)?);
            }
            Some("--state-dir") => {
                unique(&mut seen, "state-dir")?;
                common.state_dir = Some(path_value(&mut args)?);
            }
            Some("--conversation") => {
                unique(&mut seen, "conversation")?;
                common.conversation = Some(conversation_value(&mut args)?);
            }
            Some("--json") => {
                unique(&mut seen, "json")?;
                common.json = true;
            }
            Some("--local") => {
                unique(&mut seen, "local")?;
                common.local = true;
            }
            Some(value) if value.starts_with('-') => return Err("unrecognized option"),
            _ => return Err("conversation reroll accepts no positional arguments"),
        }
    }
    Ok(Command::Conversation(ConversationArgs {
        socket: common.socket,
        state_dir: common.state_dir,
        conversation: common.conversation,
        json: common.json,
        local: common.local,
    }))
}

fn parse_status(value: &str) -> Result<TaskStatus, &'static str> {
    TaskStatus::parse(value).ok_or("state must be waiting, in_progress, completed, or cancelled")
}

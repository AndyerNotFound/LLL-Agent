use super::{path_value, text_value, unique, Arguments, ClientArgs, ClientOperation, Command};
use lll_agent_loop::subagent::{
    ApprovalDecision, ControlAction, ControlRequest, DispatchRequest, MessageDelivery,
};
use std::collections::BTreeSet;

pub(super) fn parse(mut args: Arguments) -> Result<Command, &'static str> {
    let operation = text_value(&mut args)?;
    if !matches!(operation.as_str(), "dispatch" | "query" | "control") {
        return Err("expected subagent dispatch, query, or control");
    }
    let mut socket = None;
    let mut task = None;
    let mut dispatch = DispatchRequest::default();
    let mut uid = None;
    let mut action = None;
    let mut message = None;
    let mut delivery = MessageDelivery::Inbox;
    let mut approval_id = None;
    let mut decision = None;
    let mut reason = None;
    let mut seen = BTreeSet::new();
    let mut positional_only = false;
    while let Some(arg) = args.next() {
        if !positional_only {
            match arg.to_str() {
                Some("--") if operation == "dispatch" => {
                    positional_only = true;
                    continue;
                }
                Some("--socket") => {
                    unique(&mut seen, "socket")?;
                    socket = Some(path_value(&mut args)?);
                    continue;
                }
                Some("--task") if operation == "dispatch" => {
                    unique(&mut seen, "task")?;
                    if task.is_some() {
                        return Err("provide only one task or prompt");
                    }
                    task = Some(text_value(&mut args)?);
                    continue;
                }
                Some("--name") if operation == "dispatch" => {
                    unique(&mut seen, "name")?;
                    dispatch.name = Some(text_value(&mut args)?);
                    continue;
                }
                Some("--background" | "--foreground") if operation == "dispatch" => {
                    unique(&mut seen, "background")?;
                    dispatch.background = if arg == "--foreground" {
                        false
                    } else {
                        match text_value(&mut args)?.as_str() {
                            "true" => true,
                            "false" => false,
                            _ => return Err("--background requires true or false"),
                        }
                    };
                    continue;
                }
                Some("--model") if operation == "dispatch" => {
                    unique(&mut seen, "model")?;
                    dispatch.model = Some(text_value(&mut args)?);
                    continue;
                }
                Some("--approver") if operation == "dispatch" => {
                    unique(&mut seen, "approver")?;
                    let approver = text_value(&mut args)?;
                    dispatch.approver = Some(match approver.as_str() {
                        "parent" | "user" => approver,
                        // Selecting an approver is NOT impersonating that approver.
                        // The runtime must verify this UID is an actual ancestor.
                        "ancestor" => text_value(&mut args)?,
                        _ => return Err("--approver requires parent, user, or ancestor UID"),
                    });
                    continue;
                }
                Some("--allowed-tools") if operation == "dispatch" => {
                    unique(&mut seen, "allowed-tools")?;
                    // An explicit empty string intentionally grants no tools.
                    let list = args
                        .next()
                        .ok_or("--allowed-tools requires a list")?
                        .into_string()
                        .map_err(|_| "tool names must be UTF-8")?;
                    let mut tools = Vec::new();
                    let mut names = BTreeSet::new();
                    if !list.is_empty() {
                        for name in list.split(',').map(str::trim) {
                            if name.is_empty()
                                || name.starts_with('-')
                                || !names.insert(name.to_owned())
                            {
                                return Err("tool names must be nonempty and unique");
                            }
                            tools.push(name.to_owned());
                        }
                    }
                    dispatch.allowed_tools = Some(tools);
                    continue;
                }
                Some("--uid") if operation != "dispatch" => {
                    unique(&mut seen, "uid")?;
                    uid = Some(text_value(&mut args)?);
                    continue;
                }
                Some("--action") if operation == "control" => {
                    unique(&mut seen, "action")?;
                    action = Some(match text_value(&mut args)?.as_str() {
                        "cancel" => ControlAction::Cancel,
                        "send_message" => ControlAction::SendMessage,
                        "approval" => ControlAction::Approval,
                        "reroll" => ControlAction::Reroll,
                        _ => return Err("invalid control action"),
                    });
                    continue;
                }
                Some("--message") if operation == "control" => {
                    unique(&mut seen, "message")?;
                    message = Some(text_value(&mut args)?);
                    continue;
                }
                Some("--delivery") if operation == "control" => {
                    unique(&mut seen, "delivery")?;
                    delivery = match text_value(&mut args)?.as_str() {
                        "inbox" => MessageDelivery::Inbox,
                        "interrupt" => MessageDelivery::Interrupt,
                        _ => return Err("invalid message delivery"),
                    };
                    continue;
                }
                Some("--approval-id") if operation == "control" => {
                    unique(&mut seen, "approval-id")?;
                    approval_id = Some(text_value(&mut args)?);
                    continue;
                }
                Some("--decision") if operation == "control" => {
                    unique(&mut seen, "decision")?;
                    decision = Some(match text_value(&mut args)?.as_str() {
                        "approve" => ApprovalDecision::Approve,
                        "deny" => ApprovalDecision::Deny,
                        _ => return Err("invalid approval decision"),
                    });
                    continue;
                }
                Some("--reason") if operation == "control" => {
                    unique(&mut seen, "reason")?;
                    reason = Some(text_value(&mut args)?);
                    continue;
                }
                Some(value) if value.starts_with('-') => return Err("unrecognized option"),
                _ => {}
            }
        }
        if operation != "dispatch" {
            return Err("unexpected positional argument");
        }
        if task.is_some() {
            return Err("provide only one task or prompt");
        }
        task = Some(arg.into_string().map_err(|_| "prompt must be UTF-8")?);
    }
    let operation = match operation.as_str() {
        "dispatch" => ClientOperation::Dispatch {
            request: dispatch,
            task,
        },
        "query" => ClientOperation::Query { uid },
        _ => {
            let request = ControlRequest {
                uid,
                action: action.ok_or("control requires --action")?,
                defer_start: false,
                message,
                delivery,
                approval_id,
                decision,
                reason,
            };
            if seen.contains("delivery") && !matches!(&request.action, ControlAction::SendMessage) {
                return Err("--delivery only applies to send_message");
            }
            super::super::protocol::validate_control(&request)?;
            ClientOperation::Control(request)
        }
    };
    Ok(Command::Client(ClientArgs { socket, operation }))
}

pub(super) fn parse_daemon_client(mut args: Arguments) -> Result<Command, &'static str> {
    let operation = match text_value(&mut args)?.as_str() {
        "status" => ClientOperation::Status,
        "shutdown" => ClientOperation::Shutdown,
        _ => return Err("expected daemon status or shutdown"),
    };
    let mut socket = None;
    while let Some(arg) = args.next() {
        if arg != "--socket" || socket.is_some() {
            return Err("unrecognized or duplicate option");
        }
        socket = Some(path_value(&mut args)?);
    }
    Ok(Command::Client(ClientArgs { socket, operation }))
}

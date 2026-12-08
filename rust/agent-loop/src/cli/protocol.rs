//! Strict local wire types. No actor, session, or parent is client-selectable.
use lll_agent_loop::subagent::{
    ApprovalDecision, ControlAction, ControlRequest, DispatchRequest, MessageDelivery,
};
use lll_agent_loop::task_list::TaskRequest;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, Write};

pub(super) const MAX_REQUEST_BYTES: usize = 1024 * 1024;
pub(super) const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_TASK_BYTES: usize = 256 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Dispatch {
        #[serde(with = "DispatchWire")]
        request: DispatchRequest,
    },
    Query {
        uid: Option<String>,
    },
    Control {
        #[serde(with = "ControlWire")]
        request: ControlRequest,
    },
    Task {
        conversation: Option<String>,
        request: TaskRequest,
    },
    ConversationReroll {
        conversation: Option<String>,
    },
    Status,
    Shutdown,
}

// Remote derives retain duplicate/unknown-field rejection even if the library's
// public types accept additional fields in another release.
#[derive(Serialize, Deserialize)]
#[serde(remote = "DispatchRequest", deny_unknown_fields)]
struct DispatchWire {
    task: String,
    name: Option<String>,
    #[serde(default = "background_default")]
    background: bool,
    model: Option<String>,
    allowed_tools: Option<Vec<String>>,
    approver: Option<String>,
}

fn background_default() -> bool {
    true
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "ControlRequest", deny_unknown_fields)]
struct ControlWire {
    uid: Option<String>,
    action: ControlAction,
    #[serde(default, skip_serializing_if = "is_false")]
    defer_start: bool,
    message: Option<String>,
    #[serde(default = "delivery_default")]
    delivery: MessageDelivery,
    approval_id: Option<String>,
    decision: Option<ApprovalDecision>,
    reason: Option<String>,
}

fn delivery_default() -> MessageDelivery {
    MessageDelivery::Inbox
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Response {
    pub(super) ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
}

impl Response {
    pub(super) fn success(value: impl Serialize) -> Self {
        match serde_json::to_value(value) {
            Ok(result) => Self {
                ok: true,
                result: Some(result),
                error: None,
            },
            Err(_) => Self::failure("could not encode the operation result"),
        }
    }

    pub(super) fn failure(message: &'static str) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(message.into()),
        }
    }
}

pub(super) fn validate_dispatch(
    request: &DispatchRequest,
    max_bytes: usize,
) -> Result<(), &'static str> {
    if request.task.trim().is_empty() || request.task.len() > max_bytes.min(MAX_TASK_BYTES) {
        return Err("task must be nonempty and within the request size limit");
    }
    for value in [&request.name, &request.model, &request.approver]
        .into_iter()
        .flatten()
    {
        if value.trim().is_empty() || value.len() > 256 {
            return Err("dispatch identifiers must be nonempty and at most 256 bytes");
        }
    }
    if let Some(tools) = &request.allowed_tools {
        let mut names = std::collections::BTreeSet::new();
        if tools.len() > 128
            || tools
                .iter()
                .any(|name| name.trim().is_empty() || name.len() > 128 || !names.insert(name))
        {
            return Err("allowed tools must be a bounded list of unique names");
        }
    }
    Ok(())
}

pub(super) fn validate_control(request: &ControlRequest) -> Result<(), &'static str> {
    if request.defer_start {
        return Err("defer_start is only available to the Bridge host");
    }
    for value in [&request.uid, &request.approval_id].into_iter().flatten() {
        if value.trim().is_empty() || value.len() > 256 {
            return Err("control identifiers must be nonempty and at most 256 bytes");
        }
    }
    for value in [&request.message, &request.reason].into_iter().flatten() {
        if value.trim().is_empty() || value.len() > MAX_TASK_BYTES {
            return Err("control text must be nonempty and within the request size limit");
        }
    }
    match &request.action {
        ControlAction::SendMessage if request.message.is_none() => {
            return Err("send_message requires --message")
        }
        ControlAction::Approval if request.approval_id.is_none() || request.decision.is_none() => {
            return Err("approval requires --approval-id and --decision");
        }
        ControlAction::Reroll if request.uid.is_none() => return Err("reroll requires --uid"),
        _ => {}
    }
    if !matches!(&request.action, ControlAction::SendMessage)
        && (request.message.is_some() || matches!(&request.delivery, MessageDelivery::Interrupt))
    {
        return Err("message and delivery only apply to send_message");
    }
    if !matches!(&request.action, ControlAction::Approval)
        && (request.approval_id.is_some() || request.decision.is_some())
    {
        return Err("approval fields only apply to approval");
    }
    Ok(())
}

pub(super) fn validate_task(
    request: &TaskRequest,
    conversation: Option<&str>,
) -> Result<(), &'static str> {
    if let Some(value) = conversation {
        if value.trim().is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
            return Err("conversation must be nonempty and at most 256 bytes");
        }
    }
    request.validate().map_err(|_| "invalid task request")
}

/// Encode without allowing a large snapshot to grow an unbounded output buffer.
pub(super) fn encode(value: &impl Serialize, max_bytes: usize) -> Result<Vec<u8>, &'static str> {
    struct Bounded {
        bytes: Vec<u8>,
        limit: usize,
    }
    impl Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "frame limit"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut output = Bounded {
        bytes: Vec::new(),
        limit: max_bytes,
    };
    serde_json::to_writer(&mut output, value)
        .map_err(|_| "JSON frame exceeds the size limit or cannot be encoded")?;
    output.bytes.push(b'\n');
    Ok(output.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_actor_overrides_unknown_nested_fields_and_duplicate_fields() {
        for raw in [
            r#"{"operation":"query","parent":"other"}"#,
            r#"{"operation":"control","request":{"action":"approval","caller":"main"}}"#,
            r#"{"operation":"dispatch","request":{"task":"a","task":"b"}}"#,
            r#"{"operation":"status","operation":"shutdown"}"#,
        ] {
            assert!(serde_json::from_str::<Request>(raw).is_err());
        }
    }

    #[test]
    fn bridge_only_deferred_reroll_is_rejected_by_the_local_control_protocol() {
        let request: Request = serde_json::from_str(
            r#"{"operation":"control","request":{"uid":"agent","action":"reroll","defer_start":true}}"#,
        )
        .expect("the local wire type recognizes the Bridge-only field");
        let Request::Control { request } = request else {
            panic!("control request expected");
        };
        assert_eq!(
            validate_control(&request),
            Err("defer_start is only available to the Bridge host")
        );
    }

    #[test]
    fn omitted_background_is_true_and_frames_are_bounded() {
        let request: Request =
            serde_json::from_str(r#"{"operation":"dispatch","request":{"task":"hello"}}"#).unwrap();
        let Request::Dispatch { request } = request else {
            panic!("dispatch expected");
        };
        assert!(request.background);
        assert!(encode(&"a very long reply", 4).is_err());
        assert_eq!(encode(&"ok", 4).unwrap(), b"\"ok\"\n");
    }
}

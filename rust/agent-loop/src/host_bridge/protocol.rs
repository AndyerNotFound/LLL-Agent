//! Wire types for the host bridge.
//!
//! The bridge splits one agent turn across two processes:
//!
//! * **this crate** owns the loop — approval, tool execution, workspace
//!   confinement, sub-agents, compaction and concurrency;
//! * **the host** owns the transport — credentials, HTTP, streaming, quota and
//!   every tool that needs platform access.
//!
//! Neither side reaches into the other. Everything crosses as one of the
//! documents below.
//!
//! # Two families, split by `id`
//!
//! * [`HostFrame`] — the host speaking on its own initiative: open a session,
//!   start a turn, abort. No `id`.
//! * [`HostAnswer`] — the host answering a question this crate asked. Always
//!   carries the `id` of the request it answers.
//!
//! The split is not cosmetic: the reader routes by the presence of `id`, so an
//! answer can never be mistaken for a control message.
//!
//! # Why the tags are parsed by hand
//!
//! Serde's internally tagged enums silently ignore `deny_unknown_fields`, so a
//! typo in a field name would be dropped instead of reported. Both incoming
//! families are therefore parsed explicitly: the tag is removed, the remaining
//! keys are checked against the set that type accepts, and only then is the
//! body deserialised. A host that sends `{"type":"run","inpt":"…"}` is told
//! about the typo instead of running an empty prompt.
//!
//! # Why the model call is reversed
//!
//! A host that already resolves OAuth tokens, rotates them, applies proxy
//! policy and prices each request must keep doing so. Handing this crate a
//! long-lived secret would duplicate all of it and put a refresh token in a
//! second process. So the crate asks the host for a completion and receives
//! only the finished reply plus its usage: the credential never leaves the
//! host.
//!
//! # Why tool calls are reversed
//!
//! Tools that touch the phone (`phone_use`, `ask_user`, clipboard, TTS) cannot
//! move into a Rust process, and tools whose UI already exists must keep their
//! exact result shape. A host tool is registered here as a [`crate::tool::Tool`]
//! that forwards the call and blocks for the answer, so the loop, approval
//! order and parallel scheduling stay unchanged.

use crate::model::{Message, Usage};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Protocol revision. A host and a bridge that disagree refuse to run rather
/// than misinterpret a field.
pub const PROTOCOL_VERSION: u32 = 3;

/// Largest single tool argument or result body the bridge carries, in bytes.
pub const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Host -> bridge: control
// ---------------------------------------------------------------------------

/// The host speaking on its own initiative.
#[derive(Clone, Debug)]
pub enum HostFrame {
    /// First frame of a session. Carries everything needed to build one agent,
    /// so a host can start a fresh bridge per conversation.
    Open(Box<OpenRequest>),
    /// One user turn. The bridge runs until the loop stops.
    Run {
        /// Prompt text. Empty resumes queued work instead of adding a message.
        input: String,
    },
    /// Stop the current turn. The bridge still answers with `turn_end`.
    Abort,
    /// Stop the process after the current turn.
    Shutdown,
    Dispatch {
        request_id: String,
        parent_uid: Option<String>,
        request: crate::subagent::DispatchRequest,
        preset: crate::subagent::HostPreset,
    },
    Query {
        request_id: String,
        parent_uid: Option<String>,
        uid: Option<String>,
    },
    Control {
        request_id: String,
        parent_uid: Option<String>,
        request: crate::subagent::ControlRequest,
    },
}

/// Equality for the control family only.
///
/// Derived `PartialEq` is not available: `OpenRequest` carries a JSON schema,
/// and `serde_json::Value` implements `PartialEq` but not `Eq`. Comparing the
/// `Run` payload is what the parser's tests need, and that is all this does.
impl PartialEq for HostFrame {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Open(left), Self::Open(right)) => left == right,
            (Self::Run { input: left }, Self::Run { input: right }) => left == right,
            (Self::Abort, Self::Abort) => true,
            (Self::Shutdown, Self::Shutdown) => true,
            _ => false,
        }
    }
}

/// Parse one control frame.
///
/// Every key is checked before the body is deserialised, so a misspelled field
/// is an error rather than a silently dropped value.
pub fn parse_host_frame(value: Value) -> Result<HostFrame, String> {
    let mut body = into_object(value, "a control frame")?;
    let kind = take_tag(&mut body)?;
    match kind.as_str() {
        "open" => {
            let open: OpenRequest = serde_json::from_value(Value::Object(body))
                .map_err(|error| format!("malformed `open`: {error}"))?;
            Ok(HostFrame::Open(Box::new(open)))
        }
        "run" => {
            reject_unknown(&body, &["input"])?;
            let input = match body.remove("input") {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(text)) => text,
                Some(_) => return Err("`input` must be a string".into()),
            };
            Ok(HostFrame::Run { input })
        }
        "abort" => {
            reject_unknown(&body, &[])?;
            Ok(HostFrame::Abort)
        }
        "shutdown" => {
            reject_unknown(&body, &[])?;
            Ok(HostFrame::Shutdown)
        }
        "dispatch" => {
            reject_unknown(&body, &["request_id", "parent_uid", "request", "preset"])?;
            let request_id = command_id(&mut body)?;
            let parent_uid = optional_string(&mut body, "parent_uid")?;
            let request = serde_json::from_value(body.remove("request").ok_or("missing request")?)
                .map_err(|e| format!("invalid dispatch: {e}"))?;
            let preset = serde_json::from_value(
                body.remove("preset")
                    .unwrap_or_else(|| serde_json::json!({})),
            )
            .map_err(|e| format!("invalid preset: {e}"))?;
            Ok(HostFrame::Dispatch {
                request_id,
                parent_uid,
                request,
                preset,
            })
        }
        "query" => {
            reject_unknown(&body, &["request_id", "parent_uid", "uid"])?;
            Ok(HostFrame::Query {
                request_id: command_id(&mut body)?,
                parent_uid: optional_string(&mut body, "parent_uid")?,
                uid: optional_string(&mut body, "uid")?,
            })
        }
        "control" => {
            reject_unknown(&body, &["request_id", "parent_uid", "request"])?;
            let request_id = command_id(&mut body)?;
            let parent_uid = optional_string(&mut body, "parent_uid")?;
            let request = serde_json::from_value(body.remove("request").ok_or("missing request")?)
                .map_err(|e| format!("invalid control: {e}"))?;
            Ok(HostFrame::Control {
                request_id,
                parent_uid,
                request,
            })
        }
        other => Err(format!("unknown control frame `{other}`")),
    }
}

// ---------------------------------------------------------------------------
// Host -> bridge: answers
// ---------------------------------------------------------------------------

/// The host answering a request.
///
/// Deliberately not `PartialEq`: the payload carries a whole assistant message,
/// and comparing transcripts is never what a caller wants here. Match on the
/// variant instead.
///
/// The large variant is boxed at the call site instead of here, because every
/// use site already matches on the variant before touching the payload.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum HostAnswer {
    /// Provisional text for an in-flight model request. Not terminal.
    ModelDelta(ModelDelta),
    /// The finished completion.
    ModelReply(ModelReply),
    /// The result of a host tool.
    ToolReply(ToolReply),
    /// A decision on a pending tool.
    ApprovalReply(ApprovalReply),
}

impl HostAnswer {
    /// The request this answer belongs to.
    pub fn id(&self) -> &str {
        match self {
            Self::ModelDelta(answer) => &answer.id,
            Self::ModelReply(answer) => &answer.id,
            Self::ToolReply(answer) => &answer.id,
            Self::ApprovalReply(answer) => &answer.id,
        }
    }

    /// Whether this answer completes its request.
    ///
    /// Only a delta keeps the request open. Every other answer ends the
    /// exchange, so an unrecognised answer is terminal rather than leaving the
    /// caller blocked until its deadline.
    pub fn is_terminal(&self) -> bool {
        !matches!(self, Self::ModelDelta(_))
    }
}

/// Provisional model text.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelDelta {
    pub id: String,
    pub text: String,
}

/// The host's answer to a [`ModelRequest`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelReply {
    pub id: String,
    /// The assistant message exactly as the provider returned it.
    #[serde(default)]
    pub message: Option<Message>,
    #[serde(default)]
    pub usage: Usage,
    /// Upstream model that produced the reply, when it differs from the route.
    #[serde(default)]
    pub model: Option<String>,
    /// Set when the call failed. `message` is then ignored.
    #[serde(default)]
    pub error: Option<ModelError>,
}

/// Classified model failure, so the loop can decide whether to retry.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelError {
    /// `transient`, `rate_limit`, `fatal` or `context_overflow`.
    pub kind: String,
    pub detail: String,
}

/// The host's answer to a [`ToolRequest`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolReply {
    pub id: String,
    /// Result body.
    #[serde(default)]
    pub content: String,
    /// True when the body describes a failure rather than a result.
    #[serde(default)]
    pub error: bool,
}

/// The host's decision on a pending tool.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalReply {
    pub id: String,
    pub approved: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Parse one answer document.
pub fn parse_answer(value: Value) -> Result<HostAnswer, String> {
    let mut body = into_object(value, "an answer")?;
    let kind = take_tag(&mut body)?;
    let body = Value::Object(body);
    let parsed = match kind.as_str() {
        "model_delta" => serde_json::from_value(body).map(HostAnswer::ModelDelta),
        "model_reply" => serde_json::from_value(body).map(HostAnswer::ModelReply),
        "tool_reply" => serde_json::from_value(body).map(HostAnswer::ToolReply),
        "approval_reply" => serde_json::from_value(body).map(HostAnswer::ApprovalReply),
        other => return Err(format!("unknown answer type `{other}`")),
    };
    parsed.map_err(|error| format!("malformed `{kind}` answer: {error}"))
}

fn optional_string(body: &mut Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match body.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if !value.trim().is_empty() => Ok(Some(value)),
        _ => Err(format!("{key} must be a nonempty string")),
    }
}

fn command_id(body: &mut Map<String, Value>) -> Result<String, String> {
    optional_string(body, "request_id")?
        .filter(|id| id.len() <= 256)
        .ok_or_else(|| "request_id must contain 1..256 bytes".into())
}

fn into_object(value: Value, what: &str) -> Result<Map<String, Value>, String> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(format!("{what} must be a JSON object")),
    }
}

fn take_tag(body: &mut Map<String, Value>) -> Result<String, String> {
    match body.remove("type") {
        Some(Value::String(kind)) => Ok(kind),
        Some(_) => Err("`type` must be a string".into()),
        None => Err("a frame must carry a string `type`".into()),
    }
}

fn reject_unknown(body: &Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    for key in body.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unknown field `{key}`"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Bridge -> host
// ---------------------------------------------------------------------------

/// What the bridge sends to the host. Serialised only, never parsed here.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeFrame {
    /// Sent once, before anything else, after `Open` is accepted.
    Ready(ReadyNotice),
    SubAgentReply(super::subagents::SubAgentReply),
    SubAgentEvent(Box<super::subagents::SubAgentEvent>),
    /// The loop needs a completion. Exactly one `model_reply` answers it, and
    /// any number of `model_delta` frames may precede it.
    ModelRequest(ModelRequest),
    /// The loop needs a host tool to run. Exactly one `tool_reply` answers it.
    ToolRequest(ToolRequest),
    /// A tool needs a decision. Exactly one `approval_reply` answers it.
    ApprovalRequest(ApprovalRequest),
    /// The turn stopped. Always the last frame of a run.
    TurnEnd(TurnEnd),
    /// A frame could not be honoured. The bridge keeps running unless `fatal`.
    Error(ErrorNotice),
}

/// Session setup. Every field is explicit so a host cannot inherit a default it
/// did not choose.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenRequest {
    pub protocol: u32,
    /// Session identity, used to address inbox traffic and task lists.
    pub session_id: String,
    /// Root agent identity.
    pub agent_id: String,
    /// Opaque conversation slot for the task list. Defaults to `agent_id`.
    #[serde(default)]
    pub conversation: Option<String>,
    /// System prompt the host already assembled. The bridge does not build one:
    /// prompt composition belongs to the host that knows the assistant profile.
    #[serde(default)]
    pub system_prompt: String,
    /// Workspace confinement. `None` runs without workspace tools.
    #[serde(default)]
    pub workspace: Option<WorkspaceRequest>,
    /// Host tools to expose to the model, with the schemas the host wants sent.
    #[serde(default)]
    pub tools: Vec<HostToolSpec>,
    /// Loop limits. Omitted fields keep the crate defaults.
    #[serde(default)]
    pub limits: LoopLimits,
}

impl PartialEq for OpenRequest {
    fn eq(&self, other: &Self) -> bool {
        self.protocol == other.protocol
            && self.session_id == other.session_id
            && self.agent_id == other.agent_id
            && self.conversation == other.conversation
            && self.system_prompt == other.system_prompt
            && self.workspace == other.workspace
            && self.tools == other.tools
            && self.limits == other.limits
    }
}

/// One host-owned tool, declared to the model and executed by the host.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostToolSpec {
    /// Exact model-facing name. Must be unique across the whole session.
    pub name: String,
    pub description: String,
    /// JSON Schema object. Passed through unchanged.
    pub parameters: Value,
    /// Whether a call needs a decision before it runs.
    #[serde(default)]
    pub requires_approval: bool,
    /// Read-only tools may run concurrently within one batch.
    #[serde(default)]
    pub read_only: bool,
}

impl PartialEq for HostToolSpec {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.description == other.description
            && self.parameters == other.parameters
            && self.requires_approval == other.requires_approval
            && self.read_only == other.read_only
    }
}

/// Workspace settings the host has already resolved.
///
/// The host knows the real directory, the masking style and the security
/// switches; the bridge does not guess any of them.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceRequest {
    /// Absolute host path the model is confined to.
    pub root: String,
    /// Present the root as `/` or `~/` instead of its real path.
    #[serde(default)]
    pub mask_paths: bool,
    /// `"root"` or `"home"`.
    #[serde(default)]
    pub mask: Option<String>,
    /// Force masking and an offline child, whatever the other fields say.
    #[serde(default)]
    pub strict: bool,
    /// Largest file the read tool returns.
    #[serde(default)]
    pub max_read_bytes: Option<u64>,
    /// Largest captured command output, per stream.
    #[serde(default)]
    pub max_output_bytes: Option<usize>,
    /// Upper bound on one command.
    #[serde(default)]
    pub max_command_millis: Option<u64>,
    /// Upper bound on files visited by the map tool.
    #[serde(default)]
    pub max_map_files: Option<usize>,
}

impl PartialEq for WorkspaceRequest {
    fn eq(&self, other: &Self) -> bool {
        self.root == other.root
            && self.mask_paths == other.mask_paths
            && self.mask == other.mask
            && self.strict == other.strict
            && self.max_read_bytes == other.max_read_bytes
            && self.max_output_bytes == other.max_output_bytes
            && self.max_command_millis == other.max_command_millis
            && self.max_map_files == other.max_map_files
    }
}

/// Loop limits. Absent fields keep [`crate::config::AgentConfig`] defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoopLimits {
    #[serde(default)]
    pub enable_subagents: Option<bool>,
    /// Host dispatch is enabled, but model-facing delegation is supplied by the host.
    #[serde(default)]
    pub host_subagents_only: Option<bool>,
    #[serde(default)]
    pub max_agent_depth: Option<usize>,
    #[serde(default)]
    pub max_subagent_parallelism: Option<usize>,
    #[serde(default)]
    pub subagent_tool_approval: Option<bool>,
    #[serde(default)]
    pub max_steps: Option<usize>,
    #[serde(default)]
    pub max_tool_parallelism: Option<usize>,
    #[serde(default)]
    pub tool_timeout_millis: Option<u64>,
    #[serde(default)]
    pub context_token_limit: Option<usize>,
}

/// Accepted session, with the tool names the model will actually see.
///
/// The host compares this list against what it sent: a name the bridge refused
/// (because it collides with a built-in workspace tool, say) must be visible
/// before the first turn instead of surfacing as a model hallucination.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadyNotice {
    pub protocol: u32,
    pub session_id: String,
    pub agent_id: String,
    /// Every model-facing tool name, built-ins included.
    pub tools: Vec<String>,
    /// Workspace tools that were registered. Empty without a workspace.
    pub workspace_tools: Vec<String>,
}

/// One completion request.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRequest {
    /// Correlates the answer. One outstanding request at a time per turn.
    pub id: String,
    pub messages: Vec<Message>,
    /// Tool schemas in wire form, exactly as the provider expects them.
    pub tools: Vec<Value>,
    /// Route name the host should use. The host may ignore it and keep its own.
    pub model: String,
    /// True when the host should stream deltas before answering.
    pub stream: bool,
}

/// One host tool invocation.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolRequest {
    pub model: String,
    pub agent_uid: String,
    pub depth: usize,
    /// Correlates the answer.
    pub id: String,
    /// The model's call id, so the host can match its own UI state.
    pub call_id: String,
    pub name: String,
    pub arguments: Value,
    /// The `result_selector` the model attached to this call, removed from `arguments`
    /// so the host tool never sees a framework field. When present, the host answers
    /// with the unfiltered result; the requesting side narrows it to this selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_selector: Option<Value>,
    /// How long the bridge will wait. The host should stop at this deadline.
    pub timeout_millis: u64,
}

/// A decision the loop needs before a tool may run.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRequest {
    pub agent_uid: String,
    pub id: String,
    /// The model's call id, when the loop still knows it. The approval hook runs
    /// inside the tool layer, which addresses the call by name and arguments, so
    /// this is advisory: a host must key its own UI on `id`.
    #[serde(default)]
    pub call_id: Option<String>,
    pub tool_name: String,
    pub arguments: Value,
    /// Nesting depth: `0` is the root agent, `1` its children.
    pub depth: usize,
}

/// Why a turn stopped.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnEnd {
    pub turn_id: u64,
    /// `completed`, `max_steps`, `aborted` or `error`.
    pub status: String,
    /// Final assistant text, already committed to the transcript.
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub error: Option<String>,
    pub steps: usize,
    #[serde(default)]
    pub retries: usize,
    #[serde(default)]
    pub usage: Usage,
    /// One entry per successful compaction during this run, in order.
    #[serde(default)]
    pub compactions: Vec<crate::compaction::CompactionReport>,
}

/// A frame the bridge could not honour.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorNotice {
    /// `protocol`, `unsupported`, `internal` or `host`.
    pub kind: String,
    pub detail: String,
    /// True when the bridge stops after sending this.
    pub fatal: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_run_frame_parses_with_its_input() {
        let frame = parse_host_frame(json!({"type": "run", "input": "hello"})).unwrap();
        assert_eq!(
            frame,
            HostFrame::Run {
                input: "hello".into()
            }
        );
    }

    #[test]
    fn a_run_frame_may_omit_the_input_to_resume() {
        let frame = parse_host_frame(json!({"type": "run"})).unwrap();
        assert_eq!(
            frame,
            HostFrame::Run {
                input: String::new()
            }
        );
    }

    #[test]
    fn a_misspelled_run_field_is_reported_instead_of_dropped() {
        let error = parse_host_frame(json!({"type": "run", "inpt": "hello"})).unwrap_err();
        assert!(error.contains("unknown field `inpt`"), "{error}");
    }

    #[test]
    fn a_non_string_input_is_refused() {
        let error = parse_host_frame(json!({"type": "run", "input": 3})).unwrap_err();
        assert!(error.contains("`input` must be a string"), "{error}");
    }

    #[test]
    fn an_abort_carries_no_fields() {
        assert_eq!(
            parse_host_frame(json!({"type": "abort"})).unwrap(),
            HostFrame::Abort
        );
        let error = parse_host_frame(json!({"type": "abort", "extra": 1})).unwrap_err();
        assert!(error.contains("unknown field `extra`"), "{error}");
    }

    #[test]
    fn an_unknown_control_type_is_refused() {
        let error = parse_host_frame(json!({"type": "invented"})).unwrap_err();
        assert!(error.contains("unknown control frame"), "{error}");
    }

    #[test]
    fn a_frame_without_a_type_is_refused() {
        let error = parse_host_frame(json!({"input": "x"})).unwrap_err();
        assert!(error.contains("`type`"), "{error}");
    }

    #[test]
    fn a_non_object_frame_is_refused() {
        let error = parse_host_frame(json!([1, 2])).unwrap_err();
        assert!(error.contains("JSON object"), "{error}");
    }

    #[test]
    fn an_open_frame_needs_only_the_identity_fields() {
        let frame = parse_host_frame(json!({
            "type": "open",
            "protocol": PROTOCOL_VERSION,
            "session_id": "s",
            "agent_id": "a"
        }))
        .unwrap();
        let HostFrame::Open(open) = frame else {
            panic!("expected an open frame");
        };
        assert_eq!(open.protocol, PROTOCOL_VERSION);
        assert!(open.workspace.is_none());
        assert!(open.tools.is_empty());
        assert!(open.system_prompt.is_empty());
    }

    #[test]
    fn an_open_frame_with_an_unknown_field_is_refused() {
        let error = parse_host_frame(json!({
            "type": "open",
            "protocol": PROTOCOL_VERSION,
            "session_id": "s",
            "agent_id": "a",
            "tool": []
        }))
        .unwrap_err();
        assert!(error.contains("unknown field"), "{error}");
    }

    #[test]
    fn an_answer_parses_by_its_type_tag() {
        let answer = parse_answer(json!({
            "type": "tool_reply",
            "id": "t1",
            "content": "ok",
            "error": false
        }))
        .unwrap();
        assert_eq!(answer.id(), "t1");
        assert!(answer.is_terminal());
        assert!(matches!(answer, HostAnswer::ToolReply(reply) if reply.content == "ok"));
    }

    #[test]
    fn a_delta_is_the_only_non_terminal_answer() {
        let delta = parse_answer(json!({"type": "model_delta", "id": "m1", "text": "he"})).unwrap();
        assert!(!delta.is_terminal());

        let reply = parse_answer(json!({"type": "model_reply", "id": "m1"})).unwrap();
        assert!(reply.is_terminal());
    }

    #[test]
    fn an_answer_without_an_id_is_refused() {
        let error = parse_answer(json!({"type": "tool_reply", "content": "x"})).unwrap_err();
        assert!(error.contains("id"), "{error}");
    }

    #[test]
    fn an_answer_with_an_unknown_field_is_refused() {
        let error = parse_answer(json!({
            "type": "tool_reply",
            "id": "t1",
            "content": "x",
            "invented": 1
        }))
        .unwrap_err();
        assert!(error.contains("unknown field"), "{error}");
    }

    #[test]
    fn an_answer_with_an_unknown_type_is_refused() {
        let error = parse_answer(json!({"type": "invented", "id": "x"})).unwrap_err();
        assert!(error.contains("unknown answer type"), "{error}");
    }

    #[test]
    fn a_model_reply_may_omit_the_message_when_it_reports_an_error() {
        let answer = parse_answer(json!({
            "type": "model_reply",
            "id": "m1",
            "error": {"kind": "transient", "detail": "connection reset"}
        }))
        .unwrap();
        match answer {
            HostAnswer::ModelReply(reply) => {
                assert!(reply.message.is_none());
                assert_eq!(reply.error.unwrap().kind, "transient");
            }
            other => panic!("expected a model reply, got {other:?}"),
        }
    }

    #[test]
    fn a_workspace_request_keeps_unspecified_limits_absent() {
        let request: WorkspaceRequest = serde_json::from_str(r#"{"root":"/tmp/w"}"#).unwrap();
        assert_eq!(request.root, "/tmp/w");
        assert!(request.max_read_bytes.is_none());
        assert!(!request.strict);
    }

    #[test]
    fn a_tool_request_keeps_the_selector_separate_from_tool_arguments() {
        let selector = json!({"mode":"line_range","start_line":2,"end_line":4});
        let request = ToolRequest {
            model: "host".into(),
            agent_uid: "agent".into(),
            depth: 0,
            id: "tool-1".into(),
            call_id: "call-1".into(),
            name: "read_file".into(),
            arguments: json!({"path":"notes.md"}),
            result_selector: Some(selector.clone()),
            timeout_millis: 1000,
        };
        let encoded = serde_json::to_string(&request).unwrap();
        let decoded: ToolRequest = serde_json::from_str(&encoded).unwrap();

        assert_eq!(decoded.arguments, json!({"path":"notes.md"}));
        assert_eq!(decoded.result_selector, Some(selector));

        let without_selector = ToolRequest {
            result_selector: None,
            ..request
        };
        assert!(!serde_json::to_string(&without_selector)
            .unwrap()
            .contains("result_selector"));
    }

    #[test]
    fn a_model_request_carries_schemas_as_opaque_json() {
        let request = ModelRequest {
            id: "m1".into(),
            messages: Vec::new(),
            tools: vec![json!({"type": "function"})],
            model: "route".into(),
            stream: true,
        };
        let text = serde_json::to_string(&request).unwrap();
        let parsed: ModelRequest = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed.tools, vec![json!({"type": "function"})]);
        assert!(parsed.stream);
    }

    #[test]
    fn a_bridge_frame_round_trips_through_its_tag() {
        let frame = BridgeFrame::TurnEnd(TurnEnd {
            turn_id: 1,
            status: "completed".into(),
            output: "done".into(),
            error: None,
            steps: 2,
            retries: 0,
            usage: Usage::default(),
            compactions: Vec::new(),
        });
        let text = serde_json::to_string(&frame).unwrap();
        assert!(text.starts_with(r#"{"type":"turn_end""#), "{text}");
        let parsed: BridgeFrame = serde_json::from_str(&text).unwrap();
        assert!(matches!(parsed, BridgeFrame::TurnEnd(_)));
    }

    #[test]
    fn an_error_notice_round_trips() {
        let frame = BridgeFrame::Error(ErrorNotice {
            kind: "protocol".into(),
            detail: "unknown field `x`".into(),
            fatal: true,
        });
        let text = serde_json::to_string(&frame).unwrap();
        assert_eq!(
            text,
            r#"{"type":"error","kind":"protocol","detail":"unknown field `x`","fatal":true}"#
        );
    }
}

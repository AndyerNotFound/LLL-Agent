//! Tool registration and the immutable, thread-safe description of one tool
//! call.
//!
//! A [`ToolRegistry`] owns the approved tool surface. Names are validated at
//! registration time, duplicates are rejected instead of replaced, and each
//! handler is snapshotted behind an [`Arc`] that only the dispatcher ever
//! executes. After the registry moves into a
//! dispatcher it is frozen: no path can swap a handler underneath a running
//! batch.
//!
//! A [`ToolCall`] is the read-only view of one reserved invocation, shared
//! with approval prompts and handlers. It can only be assembled by the
//! dispatcher from a reply sender that `begin_tool_batch` reserved, so a
//! `ToolCall` binds the original call and inbox instance. Its [`fmt::Debug`]
//! output counts argument bytes but never prints argument contents, so logging
//! a call can never leak a payload.

use std::{collections::HashMap, fmt, sync::Arc, time::Instant};

use thiserror::Error;

use crate::{
    inbox::ToolReplySender,
    model::{
        AgentAddress, InboxError, ToolCallId, ToolOutcome, ToolRejection, ToolRequest,
        validate_identifier,
    },
};

/// Whether a tool runs on the worker's own authority or needs an approval.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApprovalPolicy {
    /// The job runs the handler as soon as it starts.
    NotRequired,
    /// The job asks the direct parent agent first, falls back to the user,
    /// and runs the handler only after an explicit approval. A denial is
    /// final and is never retried against another approver.
    Required,
}

/// One provider tool call offered to the dispatcher. Names and requests are
/// borrowed; arguments are shared, because the model context keeps them alive.
/// The dispatcher copies what its jobs outlive.
pub struct ToolInvocation<'a> {
    pub request: ToolRequest<'a>,
    pub name: &'a str,
    pub arguments: Arc<str>,
}

/// Why a tool could not be registered.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum ToolRegistryError {
    #[error("tool names must contain between 1 and 256 UTF-8 bytes")]
    InvalidName,
    #[error("tool `{0}` is already registered and registrations never replace")]
    Duplicate(String),
}

/// A registered handler snapshot. Only the dispatcher executes it, always
/// through [`Arc`], so a running batch can never observe a handler change.
pub(crate) type ToolHandler = Arc<dyn Fn(&ToolCall) -> Result<String, String> + Send + Sync>;

struct Registration {
    policy: ApprovalPolicy,
    handler: ToolHandler,
}

/// The approved tool surface. Registration is write-once: an invalid name or a
/// duplicate is rejected and never silently replaces an existing tool.
#[derive(Default)]
pub struct ToolRegistry {
    tools: HashMap<Box<str>, Registration>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers one tool. Rejects an invalid name and a duplicate instead of
    /// replacing the previous entry; the existing registration survives.
    pub fn register(
        &mut self,
        name: &str,
        policy: ApprovalPolicy,
        handler: impl Fn(&ToolCall) -> Result<String, String> + Send + Sync + 'static,
    ) -> Result<(), ToolRegistryError> {
        validate_identifier(name).map_err(|_| ToolRegistryError::InvalidName)?;
        let key: Box<str> = name.into();
        if self.tools.contains_key(&key) {
            return Err(ToolRegistryError::Duplicate(name.to_owned()));
        }
        self.tools.insert(
            key,
            Registration {
                policy,
                handler: Arc::new(handler),
            },
        );
        Ok(())
    }

    /// Snapshot of one tool's policy and handler. Registration is frozen once
    /// the registry moves into a dispatcher, so this snapshot stays valid for
    /// the whole life of the job built from it.
    pub(crate) fn get(&self, name: &str) -> Option<(ApprovalPolicy, ToolHandler)> {
        let registration = self.tools.get(name)?;
        Some((registration.policy, Arc::clone(&registration.handler)))
    }
}

impl fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Handlers are opaque; only names and policies are describable.
        f.debug_map()
            .entries(
                self.tools
                    .iter()
                    .map(|(name, registration)| (name, registration.policy)),
            )
            .finish()
    }
}

/// The immutable description of one reserved tool call, shared with approval
/// prompts and handlers. Created only by the dispatcher, from a reply sender
/// that `begin_tool_batch` reserved for exactly this invocation.
pub struct ToolCall {
    requester: AgentAddress,
    call_id: ToolCallId,
    name: Box<str>,
    arguments: Arc<str>,
    reply: ToolReplySender,
}

impl ToolCall {
    /// Only the dispatcher assembles calls, from a sender that
    /// `begin_tool_batch` reserved for exactly this invocation.
    pub(crate) fn assemble(
        reply: ToolReplySender,
        requester: AgentAddress,
        name: &str,
        arguments: Arc<str>,
    ) -> Self {
        Self {
            requester,
            call_id: reply.call_id().clone(),
            name: name.into(),
            arguments,
            reply,
        }
    }

    /// The agent whose batch reserved this call. Approval prompts show this
    /// identity to the approver.
    pub fn requester(&self) -> &AgentAddress {
        &self.requester
    }

    pub fn call_id(&self) -> &ToolCallId {
        &self.call_id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The arguments as the provider sent them. Handlers may read them;
    /// approval flows never echo them anywhere.
    pub fn arguments(&self) -> &str {
        &self.arguments
    }

    /// Argument size in UTF-8 bytes. Approval inboxes charge this against
    /// their payload budget instead of storing the arguments themselves.
    pub fn argument_bytes(&self) -> usize {
        self.arguments.len()
    }

    /// Fails closed/expired/started/completed calls before any approval is
    /// requested. The queue, not the caller, reports the terminal timeout.
    pub(crate) fn ensure_active(&self) -> Result<(), InboxError> {
        self.reply.ensure_active()
    }

    /// The call's terminal deadline. Every approval route deadline is clamped
    /// to it, so an approval can never outlive the call it guards.
    pub(crate) fn deadline(&self) -> Result<Instant, InboxError> {
        self.reply.deadline()
    }

    /// Atomic admission: re-checks liveness, marks the call started, and emits
    /// the detached dispatch receipt where the mode has one. Handlers run only
    /// after this succeeds.
    pub(crate) fn start(&self) -> Result<(), InboxError> {
        self.reply.start()
    }

    /// Typed final rejection. Releases a detached call's unused terminal
    /// reservation so the batch can drain.
    pub(crate) fn reject(&self, reason: ToolRejection) -> Result<(), InboxError> {
        self.reply.reject(reason)
    }

    pub(crate) fn complete(&self, outcome: ToolOutcome, payload: &str) -> Result<(), InboxError> {
        self.reply.complete(outcome, payload)
    }
}

impl fmt::Debug for ToolCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never render the arguments: debug output must be safe to log.
        f.debug_struct("ToolCall")
            .field("requester", &self.requester)
            .field("call_id", &self.call_id)
            .field("name", &self.name)
            .field("argument_bytes", &self.arguments.len())
            .finish()
    }
}

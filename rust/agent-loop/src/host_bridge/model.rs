//! A [`ModelClient`] whose transport lives in the host process.
//!
//! The loop asks for a completion; this client turns that into one
//! `model_request` frame, forwards any `model_delta` frames to the loop's text
//! sink, and returns the terminal `model_reply` as a [`ModelCompletion`].
//!
//! # Retry ownership
//!
//! [`HostModelClient::manages_network_retries`] returns `false` on purpose. The
//! host reports a classified failure and does not retry it itself; the loop owns
//! the attempt budget, the backoff and the "a draft was already painted, so do
//! not replay" rule. Two retry loops stacked on each other would multiply the
//! request count and hide which layer gave up.
//!
//! # Why every entry point funnels through one call
//!
//! The loop reaches a model client through three methods. Implementing them
//! separately invites the classic bug where the streaming path reports the
//! upstream model and the buffered path silently reports `None`, which then
//! changes the compaction threshold depending on whether the host streamed.

use super::channel::{Channel, ChannelError};
use super::protocol::{BridgeFrame, HostAnswer, ModelDelta, ModelError, ModelRequest};
use crate::config::AgentConfig;
use crate::model::{
    Message, ModelClient, ModelCompletion, ModelContext, ModelFailure, ModelFailureKind, Reply,
};
use serde_json::Value;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Route name reported to the model when the host does not name one.
const UNNAMED_ROUTE: &str = "host";

/// The loop's text sink: one delta at a time, and a failure means the host's
/// stdout is gone. Named so the signatures below stay readable.
type DeltaSink<'a> = &'a mut dyn FnMut(&str) -> io::Result<()>;

pub struct HostModelClient {
    channel: Arc<Channel>,
    /// Route name the host is expected to serve. Advisory: the host may keep
    /// its own route and report the upstream model back in the reply.
    route: String,
    /// Monotonic per-session id source, so two turns never collide.
    sequence: AtomicU64,
}

impl HostModelClient {
    pub fn new(channel: Arc<Channel>, route: impl Into<String>) -> Self {
        Self {
            channel,
            route: route.into(),
            sequence: AtomicU64::new(1),
        }
    }

    fn next_id(&self) -> String {
        format!("model-{}", self.sequence.fetch_add(1, Ordering::Relaxed))
    }

    fn build_request(&self, id: &str, messages: &[Message], tools: &[Value]) -> BridgeFrame {
        BridgeFrame::ModelRequest(ModelRequest {
            id: id.to_owned(),
            messages: messages.to_vec(),
            tools: tools.to_vec(),
            model: if self.route.trim().is_empty() {
                UNNAMED_ROUTE.to_owned()
            } else {
                self.route.clone()
            },
            stream: true,
        })
    }

    /// Ask the host, forwarding deltas when a sink is supplied.
    ///
    /// `sink_failed` is tracked separately from the channel result: a host that
    /// closed its own stdout mid-stream must produce a fatal failure, not a
    /// transient one that the loop would retry and duplicate.
    fn ask(
        &self,
        messages: &[Message],
        tools: &[Value],
        on_delta: Option<DeltaSink<'_>>,
    ) -> Result<ModelCompletion, ModelFailure> {
        let id = self.next_id();
        let frame = self.build_request(&id, messages, tools);
        let mut sink_failed = false;
        let mut on_delta = on_delta;
        let answer = self
            .channel
            .request_with_progress(&frame, &id, |progress| {
                if sink_failed {
                    return;
                }
                let HostAnswer::ModelDelta(ModelDelta { text, .. }) = progress else {
                    return;
                };
                if text.is_empty() {
                    return;
                }
                if let Some(sink) = on_delta.as_deref_mut() {
                    if sink(text).is_err() {
                        sink_failed = true;
                    }
                }
            })
            .map_err(to_failure)?;
        if sink_failed {
            return Err(ModelFailure::delta_sink());
        }
        into_completion(answer)
    }
}

impl ModelClient for HostModelClient {
    /// The host resolves and prices its own requests; the loop must not also
    /// retry them or the two budgets multiply.
    fn manages_network_retries(&self) -> bool {
        false
    }

    fn complete(
        &self,
        messages: &[Message],
        tools: &[Value],
        _config: &AgentConfig,
    ) -> Result<Reply, ModelFailure> {
        self.ask(messages, tools, None)
            .map(|completion| completion.reply)
    }

    /// Keep the upstream model name on the buffered path.
    ///
    /// The provided default would drop it, which changes the compaction
    /// threshold for every host that does not stream.
    fn complete_with_context(
        &self,
        messages: &[Message],
        tools: &[Value],
        _config: &AgentConfig,
        _context: &ModelContext<'_>,
    ) -> Result<ModelCompletion, ModelFailure> {
        self.ask(messages, tools, None)
    }

    /// Forward the host's deltas as they arrive.
    ///
    /// A failing sink is reported as [`ModelFailure::delta_sink`], which is
    /// fatal and never retried: text may already have been painted, so replaying
    /// the request would duplicate it.
    fn complete_with_deltas(
        &self,
        messages: &[Message],
        tools: &[Value],
        _config: &AgentConfig,
        _context: &ModelContext<'_>,
        on_delta: &mut dyn FnMut(&str) -> io::Result<()>,
    ) -> Result<ModelCompletion, ModelFailure> {
        self.ask(messages, tools, Some(on_delta))
    }
}

fn to_failure(error: ChannelError) -> ModelFailure {
    match error {
        ChannelError::Closed => ModelFailure::new(
            ModelFailureKind::Fatal,
            "the host closed the bridge during a model call",
        ),
        ChannelError::Timeout => ModelFailure::new(
            ModelFailureKind::Transient,
            "the host did not answer the model call in time",
        ),
        ChannelError::Protocol(detail) => ModelFailure::new(ModelFailureKind::Fatal, detail),
    }
}

fn into_completion(answer: HostAnswer) -> Result<ModelCompletion, ModelFailure> {
    let HostAnswer::ModelReply(reply) = answer else {
        return Err(ModelFailure::new(
            ModelFailureKind::Fatal,
            "the host answered a model request with the wrong frame",
        ));
    };
    if let Some(error) = reply.error {
        return Err(into_failure(error));
    }
    let message = reply.message.ok_or_else(|| {
        ModelFailure::new(
            ModelFailureKind::Fatal,
            "the host answered a model request without a message",
        )
    })?;
    let mut completion = ModelCompletion::new(
        Reply {
            message,
            usage: reply.usage,
        },
        0,
    );
    if let Some(model) = reply.model {
        completion = completion.with_model(model);
    }
    Ok(completion)
}

/// Map the host's classification onto the loop's.
///
/// An unknown kind is treated as fatal rather than transient: retrying a failure
/// the host could not classify would repeat it without changing the outcome.
fn into_failure(error: ModelError) -> ModelFailure {
    let kind = match error.kind.as_str() {
        "transient" => ModelFailureKind::Transient,
        "rate_limit" => ModelFailureKind::RateLimit,
        "context_overflow" => ModelFailureKind::ContextOverflow,
        _ => ModelFailureKind::Fatal,
    };
    ModelFailure::new(kind, error.detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Usage;
    use serde_json::json;

    #[test]
    fn a_transient_failure_stays_retryable() {
        let failure = into_failure(ModelError {
            kind: "transient".into(),
            detail: "reset".into(),
        });
        assert_eq!(failure.kind, ModelFailureKind::Transient);
        assert_eq!(failure.detail, "reset");
    }

    #[test]
    fn a_rate_limit_is_its_own_kind() {
        let failure = into_failure(ModelError {
            kind: "rate_limit".into(),
            detail: "429".into(),
        });
        assert_eq!(failure.kind, ModelFailureKind::RateLimit);
    }

    #[test]
    fn a_context_overflow_lets_the_loop_compact_and_retry() {
        let failure = into_failure(ModelError {
            kind: "context_overflow".into(),
            detail: "too long".into(),
        });
        assert_eq!(failure.kind, ModelFailureKind::ContextOverflow);
    }

    #[test]
    fn an_unclassified_failure_is_fatal() {
        let failure = into_failure(ModelError {
            kind: "something_new".into(),
            detail: "?".into(),
        });
        assert_eq!(failure.kind, ModelFailureKind::Fatal);
    }

    #[test]
    fn a_reply_without_a_message_is_refused() {
        let answer = HostAnswer::ModelReply(crate::host_bridge::protocol::ModelReply {
            id: "m1".into(),
            message: None,
            usage: Usage::default(),
            model: None,
            error: None,
        });
        // `unwrap_err` needs the success type to be `Debug`, and a model
        // completion deliberately is not: it carries a whole reply.
        let failure = match into_completion(answer) {
            Ok(_) => panic!("this answer must be refused"),
            Err(failure) => failure,
        };
        assert_eq!(failure.kind, ModelFailureKind::Fatal);
    }

    #[test]
    fn a_reply_reports_the_upstream_model_when_the_host_names_one() {
        let answer = HostAnswer::ModelReply(crate::host_bridge::protocol::ModelReply {
            id: "m1".into(),
            message: Some(Message::assistant("hi")),
            usage: Usage::default(),
            model: Some("gpt-5".into()),
            error: None,
        });
        let completion = into_completion(answer).unwrap();
        assert_eq!(completion.model.as_deref(), Some("gpt-5"));
        assert_eq!(completion.reply.message.content.as_deref(), Some("hi"));
    }

    #[test]
    fn a_tool_reply_answering_a_model_request_is_refused() {
        let answer = HostAnswer::ToolReply(crate::host_bridge::protocol::ToolReply {
            id: "m1".into(),
            content: "x".into(),
            error: false,
        });
        // `unwrap_err` needs the success type to be `Debug`, and a model
        // completion deliberately is not: it carries a whole reply.
        let failure = match into_completion(answer) {
            Ok(_) => panic!("this answer must be refused"),
            Err(failure) => failure,
        };
        assert_eq!(failure.kind, ModelFailureKind::Fatal);
    }

    #[test]
    fn the_route_falls_back_to_a_name_when_the_host_gives_none() {
        let channel = Channel::start_with_timeout(
            std::io::Cursor::new(Vec::new()),
            std::io::sink(),
            std::time::Duration::from_millis(10),
        );
        let client = HostModelClient::new(channel, "   ");
        let frame = client.build_request("m1", &[], &[json!({"type": "function"})]);
        match frame {
            BridgeFrame::ModelRequest(request) => {
                assert_eq!(request.model, UNNAMED_ROUTE);
                assert!(request.stream);
                assert_eq!(request.tools.len(), 1);
            }
            other => panic!("expected a model request, got {other:?}"),
        }
    }

    #[test]
    fn request_ids_are_unique_within_a_session() {
        let channel = Channel::start_with_timeout(
            std::io::Cursor::new(Vec::new()),
            std::io::sink(),
            std::time::Duration::from_millis(10),
        );
        let client = HostModelClient::new(channel, "route");
        assert_ne!(client.next_id(), client.next_id());
    }

    #[test]
    fn the_client_does_not_own_network_retries() {
        let channel = Channel::start_with_timeout(
            std::io::Cursor::new(Vec::new()),
            std::io::sink(),
            std::time::Duration::from_millis(10),
        );
        let client = HostModelClient::new(channel, "route");
        assert!(!client.manages_network_retries());
    }
}

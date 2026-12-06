//! Legacy HTTP+SSE client transport for MCP servers that predate Streamable HTTP.
//!
//! The flow is the 2024-11-05 one: `GET` the configured endpoint, wait for an
//! `endpoint` event, then POST every JSON-RPC message to the URL that event
//! carries and read the server's answers from the same event stream.
//!
//! The shape of that flow is also its attack surface, so the rules are explicit:
//!
//! * the endpoint from the event must resolve onto the configured origin. A
//!   different host or port, or an `https`-to-`http` downgrade, is refused, and a
//!   URL carrying credentials or a fragment is refused outright;
//! * a message is POSTed once and never replayed. The tool module already sends
//!   at most once and this transport adds no retry of its own;
//! * headers come from [`HttpOptions`] only;
//! * the stream ending is an error, not a quiet end of the session. The reader
//!   records it and [`LegacySseTransport::close`] reports it, so a dropped
//!   connection cannot pass as "the server had nothing more to say".
//!
//! Reads block inside `spawn_blocking` and hand chunks to the async side through a
//! bounded channel, so a stalled socket never parks a Tokio worker. Dropping the
//! transport cancels the underlying exchange and releases its request slot.

use super::http::{self, CancelOnDrop, HttpOptions, Prepared};
use crate::network::{ModuleClient, StatusCode, Url};
use crate::tool::CancellationToken;
use futures::stream::BoxStream;
use futures::StreamExt;
use rmcp::model::ServerJsonRpcMessage;
use rmcp::service::TxJsonRpcMessage;
use rmcp::transport::Transport;
use rmcp::RoleClient;
use sse_stream::{Error as SseError, Sse};
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, Semaphore};

/// Server messages buffered for the session.
const INBOUND_QUEUE: usize = 16;

/// Name of the control event that carries the message endpoint.
const ENDPOINT_EVENT: &str = "endpoint";

/// Name of the event that carries a JSON-RPC message.
const MESSAGE_EVENT: &str = "message";

/// Longest endpoint URL accepted from the server.
const MAX_ENDPOINT_BYTES: usize = 4096;

const STREAM_ENDED: &str = "the server closed the event stream";

const STREAM_FAILED: &str = "the event stream failed";

/// Where the first fatal stream problem is remembered for [`Transport::close`].
type FailureSlot = Arc<Mutex<Option<&'static str>>>;

/// Connect to a legacy SSE endpoint and return its transport.
pub(super) async fn connect(
    module: ModuleClient,
    options: HttpOptions,
) -> Result<impl Transport<RoleClient> + 'static, String> {
    let prepared = Arc::new(http::prepare(options)?);
    let cancel = CancellationToken::default();
    let request = http::get_to(&prepared, prepared.url()).map_err(|error| error.to_string())?;
    let stream = http::open_response(module.clone(), request, cancel.child())
        .await
        .map_err(|error| error.to_string())?;
    if stream.redirects != 0 {
        return Err("mcp sse transport: listener redirects are forbidden".into());
    }
    if stream.status != StatusCode::OK {
        return Err(format!(
            "mcp sse transport: the endpoint answered HTTP {}",
            stream.status.as_u16()
        ));
    }
    let media = http::media_kind(http::header_str(&stream.headers, "content-type"));
    if media != http::MediaKind::EventStream {
        return Err(
            "mcp sse transport: the endpoint did not answer with an event stream".to_string(),
        );
    }
    // A listener that silently closes must not look like "nothing more to come",
    // so this stream reports its end as an error.
    let mut events =
        http::sse_response_stream(stream, prepared.max_response_bytes(), true, cancel.child());
    let endpoint = handshake(&mut events, prepared.url()).await?;
    let (sender, receiver) = mpsc::channel(INBOUND_QUEUE);
    let failure: FailureSlot = Arc::new(Mutex::new(None));
    let reader = tokio::spawn(read_events(events, sender, Arc::clone(&failure)));
    let permits = Arc::new(Semaphore::new(prepared.max_in_flight_requests()));
    Ok(LegacySseTransport {
        module,
        prepared,
        endpoint,
        inbound: receiver,
        permits,
        cancel,
        reader,
        failure,
    })
}

/// Read events until the server names the message endpoint.
async fn handshake(
    events: &mut BoxStream<'static, Result<Sse, SseError>>,
    base: &Url,
) -> Result<Url, String> {
    loop {
        let event = match events.next().await {
            Some(Ok(event)) => event,
            Some(Err(_)) => {
                return Err(format!(
                    "mcp sse transport: {STREAM_FAILED} before the endpoint event"
                ));
            }
            None => {
                return Err(format!(
                    "mcp sse transport: {STREAM_ENDED} before the endpoint event"
                ));
            }
        };
        if event.event.as_deref() != Some(ENDPOINT_EVENT) {
            continue;
        }
        let data = event.data.unwrap_or_default();
        return resolve_endpoint(base, &data)
            .map_err(|error| format!("mcp sse transport: {error}"));
    }
}

/// Resolve the `endpoint` event payload against the configured endpoint.
///
/// Only a same-origin URL is accepted: the transport posts session ids and user
/// headers there, so a different origin would receive both.
pub(super) fn resolve_endpoint(base: &Url, data: &str) -> Result<Url, String> {
    let data = data.trim();
    if data.is_empty() {
        return Err("the endpoint event carried no URL".to_string());
    }
    if data.len() > MAX_ENDPOINT_BYTES {
        return Err("the endpoint event URL is too long".to_string());
    }
    if data.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("the endpoint event URL contains whitespace or control characters".to_string());
    }
    let resolved = base
        .join(data)
        .map_err(|_| "the endpoint event URL could not be resolved".to_string())?;
    if !resolved.username().is_empty() || resolved.password().is_some() {
        return Err("the endpoint event URL carries credentials".to_string());
    }
    if resolved.fragment().is_some() {
        return Err("the endpoint event URL carries a fragment".to_string());
    }
    if !same_origin(base, &resolved) {
        return Err("the endpoint event URL is not on the configured origin".to_string());
    }
    Ok(resolved)
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

fn is_message_event(event: Option<&str>) -> bool {
    matches!(event, None | Some("") | Some(MESSAGE_EVENT))
}

/// Forward JSON-RPC messages from the event stream; record how it ended.
async fn read_events(
    mut events: BoxStream<'static, Result<Sse, SseError>>,
    sender: mpsc::Sender<ServerJsonRpcMessage>,
    failure: FailureSlot,
) {
    while let Some(item) = events.next().await {
        let event = match item {
            Ok(event) => event,
            Err(_) => {
                record(&failure, STREAM_FAILED);
                return;
            }
        };
        // Control frames (a repeated `endpoint`, pings) are not session messages.
        if !is_message_event(event.event.as_deref()) {
            continue;
        }
        let Some(data) = event.data else {
            continue;
        };
        let message = match serde_json::from_str::<ServerJsonRpcMessage>(&data) {
            Ok(message) => message,
            // One unusable frame must not tear down a working session; the
            // protocol layer will report the missing reply itself.
            Err(_) => continue,
        };
        if sender.send(message).await.is_err() {
            return;
        }
    }
    record(&failure, STREAM_ENDED);
}

fn record(failure: &FailureSlot, detail: &'static str) {
    let mut slot = failure
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    slot.get_or_insert(detail);
}

/// A failure of the legacy transport, described without URL or header values.
#[derive(Debug)]
pub(super) struct SseFailure {
    detail: &'static str,
}

impl SseFailure {
    fn new(detail: &'static str) -> Self {
        Self { detail }
    }

    fn closed() -> Self {
        Self::new("the transport is already closed")
    }

    fn unreachable_endpoint() -> Self {
        Self::new("the message endpoint could not be reached")
    }

    fn rejected() -> Self {
        Self::new("the message endpoint rejected the request")
    }
}

impl fmt::Display for SseFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "mcp sse transport: {}", self.detail)
    }
}

impl std::error::Error for SseFailure {}

/// The HTTP+SSE transport: one listener stream in, one message endpoint out.
pub(super) struct LegacySseTransport {
    module: ModuleClient,
    prepared: Arc<Prepared>,
    /// Message endpoint named by the server; fixed for the life of the transport.
    endpoint: Url,
    inbound: mpsc::Receiver<ServerJsonRpcMessage>,
    permits: Arc<Semaphore>,
    cancel: CancellationToken,
    reader: tokio::task::JoinHandle<()>,
    failure: FailureSlot,
}

impl Drop for LegacySseTransport {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.reader.abort();
    }
}

impl Transport<RoleClient> for LegacySseTransport {
    type Error = SseFailure;

    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let module = self.module.clone();
        let prepared = Arc::clone(&self.prepared);
        let endpoint = self.endpoint.clone();
        let permits = Arc::clone(&self.permits);
        let cancel = self.cancel.child();
        async move {
            // A bounded queue: the session waits rather than piling up sends.
            let _permit = permits
                .acquire_owned()
                .await
                .map_err(|_| SseFailure::closed())?;
            let request = http::post_to(&prepared, &endpoint, &item)
                .map_err(|_| SseFailure::new("the message could not be prepared"))?;
            let mut guard = CancelOnDrop::new(cancel.clone());
            let opened = http::open_response(module, request, cancel).await;
            guard.disarm();
            let stream = opened.map_err(|_| SseFailure::unreachable_endpoint())?;
            // The reply arrives on the event stream, so the POST body is unused;
            // dropping the response releases its slot without buffering it.
            if !stream.status.is_success() {
                return Err(SseFailure::rejected());
            }
            Ok(())
        }
    }

    async fn receive(&mut self) -> Option<ServerJsonRpcMessage> {
        self.inbound.recv().await
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        self.cancel.cancel();
        self.reader.abort();
        let recorded = *self
            .failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match recorded {
            Some(detail) => Err(SseFailure::new(detail)),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://mcp.example/sse").expect("base url")
    }

    #[test]
    fn relative_references_resolve_against_the_configured_endpoint() {
        for (data, expected) in [
            (
                "message?session_id=1",
                "https://mcp.example/message?session_id=1",
            ),
            ("/message", "https://mcp.example/message"),
            ("?session_id=2", "https://mcp.example/sse?session_id=2"),
            ("https://mcp.example/message", "https://mcp.example/message"),
            ("message", "https://mcp.example/message"),
        ] {
            let resolved = resolve_endpoint(&base(), data).expect(data);
            assert_eq!(resolved.as_str(), expected, "{data}");
        }
    }

    #[test]
    fn the_endpoint_must_stay_on_the_configured_origin() {
        for data in [
            // A downgrade would send the session id in clear text.
            "http://mcp.example/message",
            "https://other.example/message",
            "https://mcp.example:8443/message",
            "//other.example/message",
            "https://mcp.example/message#fragment",
        ] {
            assert!(
                resolve_endpoint(&base(), data).is_err(),
                "{data} must be refused"
            );
        }
    }

    #[test]
    fn credentials_and_unsafe_payloads_are_refused() {
        for data in [
            "",
            "   ",
            "https://user:secret@mcp.example/message",
            "https://user@mcp.example/message",
            "message\npath",
            "mess age",
        ] {
            assert!(
                resolve_endpoint(&base(), data).is_err(),
                "{data} must be refused"
            );
        }
        let long = "a".repeat(MAX_ENDPOINT_BYTES + 1);
        assert!(resolve_endpoint(&base(), &long).is_err());
    }

    #[test]
    fn only_message_frames_carry_json_rpc_payloads() {
        assert!(is_message_event(None));
        assert!(is_message_event(Some("")));
        assert!(is_message_event(Some("message")));
        assert!(!is_message_event(Some("endpoint")));
        assert!(!is_message_event(Some("ping")));
    }

    #[test]
    fn failures_name_what_happened_without_the_endpoint() {
        let text = SseFailure::new(STREAM_ENDED).to_string();
        assert_eq!(
            text,
            "mcp sse transport: the server closed the event stream"
        );
        assert!(!text.contains("mcp.example"));
    }
}

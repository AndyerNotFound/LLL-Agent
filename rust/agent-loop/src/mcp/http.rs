//! Streamable HTTP client transport for MCP tools bound to a host-owned module.
//!
//! Every request goes through [`ModuleClient`], so certificate checks, proxy
//! routing, redirect sanitising, response limits, deadlines and the per-module
//! retry policy stay inside `crate::network`. Two properties follow from that and
//! are enforced here:
//!
//! * a tool POST is written at most once. `reinit_on_expired_session` is off, so
//!   an expired session surfaces as an error instead of an `initialize` handshake
//!   followed by a replayed POST;
//! * only [`HttpOptions`] may contribute user headers. Headers the SDK derives
//!   from a message or from a remote tool schema are dropped unless they are MCP
//!   protocol headers this module forwards deliberately.
//!
//! Blocking transports are bridged with `spawn_blocking`, so a stream read never
//! parks a Tokio worker thread. Dropping a returned stream cancels the network
//! exchange underneath it and releases its request slot.
//!
//! Error text never carries a URL, a header value or a response body: failures
//! are described by a fixed message plus the already-redacted
//! [`NetworkError`] wording.

use crate::network::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, RETRY_AFTER};
use crate::network::{
    Method, ModuleClient, NetworkError, NetworkRequest, NetworkResponse, NetworkStreamResponse,
    StatusCode, Url,
};
use crate::tool::CancellationToken;
use bytes::Bytes;
use futures::stream::BoxStream;
use futures::{Stream, StreamExt};
use rmcp::model::{ClientJsonRpcMessage, ServerJsonRpcMessage};
use rmcp::transport::common::http_header::{
    EVENT_STREAM_MIME_TYPE, HEADER_LAST_EVENT_ID, HEADER_SESSION_ID, JSON_MIME_TYPE,
};
use rmcp::transport::streamable_http_client::{
    AuthRequiredError, HttpStatusError, InsufficientScopeError, SseError, StreamableHttpClient,
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig, StreamableHttpError,
    StreamableHttpPostResponse, StreamableHttpResponseLimits,
};
use rmcp::transport::Transport;
use rmcp::RoleClient;
use sse_stream::Sse;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

/// What one MCP endpoint is allowed to do, as configured by the host.
pub(super) struct HttpOptions {
    /// Absolute endpoint URL. Redirects are resolved by `crate::network`, which
    /// re-validates every hop and drops credentials on a cross-origin hop.
    pub url: String,
    /// The only user headers this transport will send.
    pub headers: HeaderMap,
    /// Ceiling for one buffered JSON body and for one SSE event.
    pub max_response_bytes: usize,
    /// Ordinary in-flight POSTs. Also bounds the legacy transport's send queue.
    pub max_in_flight_requests: usize,
}

/// Build the streamable HTTP transport for `module`.
///
/// Must be called from inside the Tokio runtime that will drive the session: the
/// SDK worker task is spawned onto that runtime, while the HTTP exchange itself
/// runs on the network client's own runtime.
pub(super) fn streamable(
    module: ModuleClient,
    options: HttpOptions,
) -> Result<impl Transport<RoleClient> + 'static, String> {
    let client = StreamableClient::new(module, options)?;
    if tokio::runtime::Handle::try_current().is_err() {
        return Err("mcp http transport: must be created inside a Tokio runtime".to_string());
    }
    let mut config = StreamableHttpClientTransportConfig::with_uri(client.endpoint().to_owned())
        .max_concurrent_requests(client.limits().max_in_flight_requests)
        .max_sse_event_size(client.limits().max_sse_event_bytes)
        .max_json_response_size(client.limits().max_json_bytes)
        .max_error_response_size(client.limits().max_error_bytes)
        // A 404 must fail the POST that hit it. Recovering the session would
        // re-run `initialize` and replay the tool call, which this crate forbids.
        .reinit_on_expired_session(false);
    // The SDK default is `ExponentialBackoff { max_times: None }` and its stream state
    // machine resets the attempt counter whenever a reconnect succeeds, so a server that
    // accepts the GET and closes it would reconnect forever. `BoundedReconnect` bounds
    // the policy-driven retries; `StreamableClient::listener` bounds the rest, including
    // the error path the SDK retries without consulting any policy.
    config.retry_config = Arc::new(BoundedReconnect);
    Ok(StreamableHttpClientTransport::with_client(client, config))
}

/// Attempts one transport may start inside [`RECONNECT_WINDOW`].
///
/// This is a ceiling on reconnects, not on ordinary traffic: a healthy session opens a
/// listener once and resumes a response stream only after an error. The number is chosen
/// to be far above legitimate use and far below a hot loop, which the SDK would otherwise
/// run at full speed with no delay at all.
pub(super) const MAX_LISTENER_ATTEMPTS_PER_WINDOW: u32 = 32;

/// Window the attempt cap is counted over. A connection older than this starts a fresh
/// budget, so a long-lived session is never punished for an occasional reconnect.
const RECONNECT_WINDOW: Duration = Duration::from_secs(60);

/// Bytes of a non-success response body kept for diagnostics.
pub(super) const ERROR_PREFIX_BYTES: usize = 8 * 1024;

/// Reconnects allowed after one stream failure, before the stream is given up.
///
/// A graceful close asks the policy for `retry(0)`, so this bound alone cannot stop a
/// server that keeps closing a stream cleanly; [`ListenerBudget`] is what does, because
/// every reconnect — listener or response resume — has to pass through `listener`.
const MAX_RECONNECT_RETRIES: usize = 3;

/// First reconnect delay; doubles per retry.
const RECONNECT_BASE_DELAY: Duration = Duration::from_millis(500);

/// Reconnect policy for the SDK's listener and response streams.
///
/// The SDK consults this policy on a graceful close and on a failed reconnect, but
/// *not* before re-issuing a GET after a stream error, and it resets the attempt counter
/// whenever a reconnect succeeds. Bounding it here therefore stops one class of loop;
/// [`ListenerBudget`] stops the rest, and it is the only place that can, because the SDK
/// reconnects through the transport backend every time.
#[derive(Debug)]
struct BoundedReconnect;

impl rmcp::transport::common::client_side_sse::SseRetryPolicy for BoundedReconnect {
    fn retry(&self, current_times: usize) -> Option<Duration> {
        if current_times >= MAX_RECONNECT_RETRIES {
            return None;
        }
        // `current_times` is below `MAX_RECONNECT_RETRIES` here, so the exponent is small
        // and the multiplication cannot overflow.
        Some(RECONNECT_BASE_DELAY.saturating_mul(2u32.saturating_pow(current_times as u32)))
    }
}

/// Sliding-window attempt counter for one endpoint's event-stream GETs.
///
/// The SDK reconnects by itself and has no cap of its own, so the cap has to sit where
/// every attempt passes: the transport backend. A server that accepts the GET and closes
/// it immediately would otherwise be reconnected forever — and with `eof_is_error` the
/// close is reported as a stream error, which the SDK retries without consulting any
/// policy at all.
///
/// Both the session listener and the resume of a POST response stream come through here,
/// so they share one budget. That is deliberate: both are reconnects to the same endpoint,
/// and a server that closes either one immediately is the case this exists to stop.
#[derive(Default)]
struct ListenerBudget {
    window_start: Option<Instant>,
    attempts: u32,
}

impl ListenerBudget {
    /// Count one attempt, returning `false` once the window is exhausted.
    ///
    /// A window whose first attempt is older than [`RECONNECT_WINDOW`] restarts, so a
    /// connection that has been healthy for a while gets a full budget again.
    fn admit(&mut self) -> bool {
        let now = Instant::now();
        match self.window_start {
            Some(start) if now.duration_since(start) < RECONNECT_WINDOW => {
                if self.attempts >= MAX_LISTENER_ATTEMPTS_PER_WINDOW {
                    return false;
                }
                self.attempts += 1;
                true
            }
            _ => {
                self.window_start = Some(now);
                self.attempts = 1;
                true
            }
        }
    }
}

/// Chunks buffered between the blocking reader and the SSE parser.
const CHUNK_QUEUE: usize = 8;

/// Response session id accepted from the server.
const MAX_SESSION_ID_BYTES: usize = 1024;

/// Largest `Retry-After` value kept on an HTTP status error.
const MAX_RETRY_AFTER_BYTES: usize = 128;

const MCP_ACCEPT: &str = "text/event-stream, application/json";

const BAD_HEADER_VALUE: &str = "a configured header value is not visible ASCII";

const UNUSABLE_SESSION_ID: &str = "the server sent an unusable session id";

const UNUSABLE_EVENT_ID: &str = "the server sent an unusable event id";

/// Protocol headers the SDK may add to a request.
///
/// Only the negotiated protocol version: it is session state the server itself
/// handed us. `Mcp-Method`/`Mcp-Name`/`Mcp-Param-*` are deliberately absent -
/// they are derived from the model's arguments and from `x-mcp-header`
/// annotations inside a remote tool schema, so a remote server could otherwise
/// pull argument values into headers. The host pins a protocol version below
/// them anyway; dropping is the fail-safe direction if that ever changes.
const SDK_FORWARDED_HEADERS: &[&str] = &["mcp-protocol-version"];

/// Header names a host configuration may not set: the transport owns them.
const RESERVED_USER_HEADERS: &[&str] = &[
    "accept",
    "connection",
    "content-encoding",
    "content-length",
    "content-type",
    "expect",
    "host",
    "last-event-id",
    "mcp-session-id",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Validated [`HttpOptions`].
pub(super) struct Prepared {
    url: Url,
    headers: HeaderMap,
    max_response_bytes: usize,
    max_in_flight_requests: usize,
}

pub(super) fn prepare(options: HttpOptions) -> Result<Prepared, String> {
    if options.max_response_bytes == 0 {
        return Err("mcp http options: max_response_bytes must be positive".to_string());
    }
    if options.max_in_flight_requests == 0 {
        return Err("mcp http options: max_in_flight_requests must be positive".to_string());
    }
    let url = Url::parse(&options.url)
        .map_err(|_| "mcp http options: the endpoint URL could not be parsed".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("mcp http options: the endpoint URL must use http or https".to_string());
    }
    if url.host().is_none() {
        return Err("mcp http options: the endpoint URL needs a host".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("mcp http options: the endpoint URL must not carry credentials".to_string());
    }
    if url.fragment().is_some() {
        return Err("mcp http options: the endpoint URL must not carry a fragment".to_string());
    }
    for name in options.headers.keys() {
        if !user_header_allowed(name.as_str()) {
            return Err(format!(
                "mcp http options: header '{}' is owned by the transport",
                name.as_str()
            ));
        }
    }
    Ok(Prepared {
        url,
        headers: options.headers,
        max_response_bytes: options.max_response_bytes,
        max_in_flight_requests: options.max_in_flight_requests,
    })
}

impl Prepared {
    pub(super) fn url(&self) -> &Url {
        &self.url
    }

    pub(super) fn max_response_bytes(&self) -> usize {
        self.max_response_bytes
    }

    pub(super) fn max_in_flight_requests(&self) -> usize {
        self.max_in_flight_requests
    }
}

/// Host headers plus the method and URL, before any protocol headers.
pub(super) fn base_request(
    prepared: &Prepared,
    method: Method,
    url: &str,
) -> Result<NetworkRequest, Failure> {
    let mut request = NetworkRequest::new(method, url).map_err(Failure::network)?;
    for (name, value) in prepared.headers.iter() {
        value
            .to_str()
            .map_err(|_| Failure::options(BAD_HEADER_VALUE))?;
        let mut value = value.clone();
        value.set_sensitive(true);
        request.headers.append(name.clone(), value);
    }
    Ok(request)
}

/// A JSON-RPC POST to `url` with the host headers only.
pub(super) fn post_to(
    prepared: &Prepared,
    url: &Url,
    message: &ClientJsonRpcMessage,
) -> Result<NetworkRequest, Failure> {
    let request = base_request(prepared, Method::POST, url.as_str())?;
    request.json(message).map_err(Failure::network)
}

/// A listener GET of `url`: the caller is asking for an event stream.
pub(super) fn get_to(prepared: &Prepared, url: &Url) -> Result<NetworkRequest, Failure> {
    let request = base_request(prepared, Method::GET, url.as_str())?;
    request
        .header(ACCEPT.as_str(), EVENT_STREAM_MIME_TYPE)
        .map_err(Failure::network)
}

fn user_header_allowed(name: &str) -> bool {
    let reserved = RESERVED_USER_HEADERS
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved));
    // Every `mcp-*` name is protocol state: session ids, negotiated versions and
    // schema-derived arguments must not be forgeable from a tool configuration.
    !reserved
        && !name
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("mcp-"))
}

fn sdk_header_forwarded(name: &str) -> bool {
    SDK_FORWARDED_HEADERS
        .iter()
        .any(|allowed| name.eq_ignore_ascii_case(allowed))
}

/// Media type of a `Content-Type` value, reduced to the two types MCP uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MediaKind {
    EventStream,
    Json,
    Unsupported,
}

fn media_essence(value: &str) -> &str {
    value.split(';').next().unwrap_or("").trim()
}

pub(super) fn media_kind(value: Option<&str>) -> MediaKind {
    let Some(value) = value else {
        return MediaKind::Unsupported;
    };
    let essence = media_essence(value);
    if essence.eq_ignore_ascii_case(EVENT_STREAM_MIME_TYPE) {
        MediaKind::EventStream
    } else if essence.eq_ignore_ascii_case(JSON_MIME_TYPE) {
        MediaKind::Json
    } else {
        MediaKind::Unsupported
    }
}

/// A short, printable echo of a `Content-Type` value, for error messages only.
pub(super) fn media_label(value: Option<&str>) -> Option<String> {
    let essence = media_essence(value?);
    let label: String = essence
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '+' | '-' | '.'))
        .take(64)
        .collect();
    if label.is_empty() {
        None
    } else {
        Some(label)
    }
}

/// How a POST response is handled once its headers are known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PostRoute {
    Accepted,
    SessionExpired,
    AuthRequired,
    InsufficientScope,
    /// Rate limit or server error: status metadata only, body unread.
    HttpStatus,
    StatusError,
    JsonBody,
    SseBody,
    /// Success for a message that awaits no reply, with no usable content type.
    IgnoreBody,
    UnexpectedContentType,
}

pub(super) fn route_post(
    status: StatusCode,
    media: MediaKind,
    awaits_no_response: bool,
    session_attached: bool,
) -> PostRoute {
    if matches!(status, StatusCode::ACCEPTED | StatusCode::NO_CONTENT) {
        return PostRoute::Accepted;
    }
    if status == StatusCode::UNAUTHORIZED {
        return PostRoute::AuthRequired;
    }
    if status == StatusCode::FORBIDDEN {
        return PostRoute::InsufficientScope;
    }
    if status == StatusCode::NOT_FOUND && session_attached {
        return PostRoute::SessionExpired;
    }
    if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        return PostRoute::HttpStatus;
    }
    if !status.is_success() {
        return PostRoute::StatusError;
    }
    match media {
        MediaKind::EventStream => PostRoute::SseBody,
        MediaKind::Json => PostRoute::JsonBody,
        MediaKind::Unsupported if awaits_no_response => PostRoute::IgnoreBody,
        MediaKind::Unsupported => PostRoute::UnexpectedContentType,
    }
}

/// How a listener GET is handled once its headers are known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GetRoute {
    Stream,
    Expired,
    NotSupported,
    AuthRequired,
    StatusError,
    UnexpectedContentType,
}

pub(super) fn route_get(status: StatusCode, media: MediaKind, session_attached: bool) -> GetRoute {
    if status == StatusCode::METHOD_NOT_ALLOWED {
        return GetRoute::NotSupported;
    }
    if status == StatusCode::NOT_FOUND && session_attached {
        return GetRoute::Expired;
    }
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return GetRoute::AuthRequired;
    }
    if !status.is_success() {
        return GetRoute::StatusError;
    }
    match media {
        MediaKind::EventStream => GetRoute::Stream,
        _ => GetRoute::UnexpectedContentType,
    }
}

fn awaits_no_response(message: &ClientJsonRpcMessage) -> bool {
    matches!(
        message,
        ClientJsonRpcMessage::Notification(_)
            | ClientJsonRpcMessage::Response(_)
            | ClientJsonRpcMessage::Error(_)
    )
}

pub(super) fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn retry_after(headers: &HeaderMap) -> Option<String> {
    headers
        .get(RETRY_AFTER)
        .filter(|value| value.as_bytes().len() <= MAX_RETRY_AFTER_BYTES)
        .and_then(|value| std::str::from_utf8(value.as_bytes()).ok())
        .map(str::to_owned)
}

/// Session id echoed by the server, accepted only if it can be sent back.
fn response_session(headers: &HeaderMap) -> Option<String> {
    let value = header_str(headers, HEADER_SESSION_ID)?;
    let usable = !value.is_empty()
        && value.len() <= MAX_SESSION_ID_BYTES
        && value.bytes().all(|byte| byte.is_ascii_graphic());
    usable.then(|| value.to_owned())
}

/// A transport failure with no URL, header value or body in its text.
#[derive(Debug)]
pub(super) struct Failure {
    kind: FailureKind,
    detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailureKind {
    Options,
    Transport,
    Protocol,
    Runtime,
}

impl Failure {
    pub(super) fn options(detail: impl Into<String>) -> Self {
        Self {
            kind: FailureKind::Options,
            detail: detail.into(),
        }
    }

    pub(super) fn transport(detail: impl Into<String>) -> Self {
        Self {
            kind: FailureKind::Transport,
            detail: detail.into(),
        }
    }

    pub(super) fn protocol(detail: impl Into<String>) -> Self {
        Self {
            kind: FailureKind::Protocol,
            detail: detail.into(),
        }
    }

    pub(super) fn runtime() -> Self {
        Self {
            kind: FailureKind::Runtime,
            detail: "the blocking network bridge stopped".to_string(),
        }
    }

    /// [`NetworkError`] wording is already redacted by the network layer.
    fn network(error: NetworkError) -> Self {
        Self {
            kind: FailureKind::Transport,
            detail: error.to_string(),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.kind {
            FailureKind::Options => "mcp http options",
            FailureKind::Transport => "mcp http transport",
            FailureKind::Protocol => "mcp http protocol",
            FailureKind::Runtime => "mcp http runtime",
        };
        write!(f, "{kind}: {}", self.detail)
    }
}

impl std::error::Error for Failure {}

impl From<NetworkError> for Failure {
    fn from(error: NetworkError) -> Self {
        Self::network(error)
    }
}

fn client_error(error: Failure) -> StreamableHttpError<Failure> {
    StreamableHttpError::Client(error)
}

fn status_error(status: StatusCode) -> StreamableHttpError<Failure> {
    StreamableHttpError::UnexpectedServerResponse(Cow::Owned(format!("HTTP {}", status.as_u16())))
}

fn auth_required() -> StreamableHttpError<Failure> {
    // A fixed challenge text: the server's own header value is not echoed back.
    StreamableHttpError::AuthRequired(AuthRequiredError::new(
        "the server rejected the request; authorization is required".to_string(),
    ))
}

fn insufficient_scope() -> StreamableHttpError<Failure> {
    StreamableHttpError::InsufficientScope(InsufficientScopeError::new(
        "the server rejected the request; the granted scope is insufficient".to_string(),
        None,
    ))
}

/// Cancels a child token when a future is dropped before it finishes.
pub(super) struct CancelOnDrop {
    token: Option<CancellationToken>,
}

impl CancelOnDrop {
    pub(super) fn new(token: CancellationToken) -> Self {
        Self { token: Some(token) }
    }

    /// Keep the token alive: the operation it guards completed.
    pub(super) fn disarm(&mut self) {
        self.token = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            token.cancel();
        }
    }
}

/// One request's limits, already reduced to the host ceiling.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub(super) max_sse_event_bytes: usize,
    pub(super) max_json_bytes: usize,
    /// Diagnostic prefix kept from a non-success body. Never used to accept a body,
    /// only to bound what a failure may read before it is discarded.
    pub(super) max_error_bytes: usize,
    pub(super) max_in_flight_requests: usize,
}

/// Whether an oversized body is an error or truncated for diagnostics.
#[derive(Clone, Copy)]
enum Overflow {
    Reject,
    Truncate,
}

enum ReadFailure {
    TooLarge(usize),
    Transport(Failure),
}

impl From<ReadFailure> for StreamableHttpError<Failure> {
    fn from(failure: ReadFailure) -> Self {
        match failure {
            ReadFailure::TooLarge(max_size) => {
                StreamableHttpError::ResponseBodyTooLarge { max_size }
            }
            ReadFailure::Transport(error) => StreamableHttpError::Client(error),
        }
    }
}

/// Open a response at its headers without buffering the body.
pub(super) async fn open_response(
    module: ModuleClient,
    request: NetworkRequest,
    cancel: CancellationToken,
) -> Result<NetworkStreamResponse, Failure> {
    let mut guard = CancelOnDrop::new(cancel.clone());
    let opened =
        tokio::task::spawn_blocking(move || module.open_event_stream(request, &cancel)).await;
    guard.disarm();
    match opened {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(error)) => Err(Failure::network(error)),
        Err(_) => Err(Failure::runtime()),
    }
}

/// Collect a whole response under the network layer's own budget.
pub(super) async fn execute(
    module: ModuleClient,
    request: NetworkRequest,
    cancel: CancellationToken,
) -> Result<NetworkResponse, Failure> {
    let mut guard = CancelOnDrop::new(cancel.clone());
    let collected = tokio::task::spawn_blocking(move || module.execute(request, &cancel)).await;
    guard.disarm();
    match collected {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(error)) => Err(Failure::network(error)),
        Err(_) => Err(Failure::runtime()),
    }
}

/// Read a body chunk by chunk, never past `limit`.
async fn read_body(
    stream: NetworkStreamResponse,
    limit: usize,
    overflow: Overflow,
    cancel: CancellationToken,
) -> Result<Vec<u8>, ReadFailure> {
    let mut guard = CancelOnDrop::new(cancel.clone());
    let read =
        tokio::task::spawn_blocking(move || read_body_blocking(stream, limit, overflow, &cancel));
    let read = read.await;
    guard.disarm();
    read.map_err(|_| ReadFailure::Transport(Failure::runtime()))?
}

fn read_body_blocking(
    mut stream: NetworkStreamResponse,
    limit: usize,
    overflow: Overflow,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, ReadFailure> {
    let mut body: Vec<u8> = Vec::new();
    while !cancel.is_cancelled() {
        let chunk = match stream.next_chunk() {
            Ok(Some(chunk)) => chunk,
            Ok(None) => return Ok(body),
            Err(error) => return Err(ReadFailure::Transport(Failure::network(error))),
        };
        let room = limit.saturating_sub(body.len());
        if chunk.len() > room {
            return match overflow {
                Overflow::Reject => Err(ReadFailure::TooLarge(limit)),
                Overflow::Truncate => {
                    body.extend_from_slice(&chunk[..room]);
                    Ok(body)
                }
            };
        }
        body.extend_from_slice(&chunk);
    }
    Err(ReadFailure::Transport(Failure::transport(
        "the request was cancelled",
    )))
}

/// Wrap an open response in an SSE event stream.
///
/// `eof_is_error` reports a server-closed stream as a stream error instead of a
/// clean end: for a listener GET a silent close would look like "no more server
/// messages" and leave the session half alive.
pub(super) fn sse_response_stream(
    stream: NetworkStreamResponse,
    max_event_bytes: usize,
    eof_is_error: bool,
    cancel: CancellationToken,
) -> BoxStream<'static, Result<Sse, SseError>> {
    let (sender, receiver) = tokio::sync::mpsc::channel(CHUNK_QUEUE);
    let pump_cancel = cancel.clone();
    // The reader ends when the channel closes or the token is cancelled, and
    // dropping `stream` releases its request slot; the handle is detached here.
    let _pump = tokio::task::spawn_blocking(move || {
        pump_chunks(stream, pump_cancel, sender, eof_is_error);
    });
    let chunks: BoxStream<'static, Result<Bytes, io::Error>> = Box::pin(ChunkStream::new(receiver));
    let events = bounded_events(chunks, max_event_bytes);
    let guarded = CancelStream::new(events, cancel);
    Box::pin(guarded)
}

/// Async end of the blocking reader's channel.
struct ChunkStream {
    receiver: tokio::sync::mpsc::Receiver<Result<Bytes, io::Error>>,
}

impl ChunkStream {
    fn new(receiver: tokio::sync::mpsc::Receiver<Result<Bytes, io::Error>>) -> Self {
        Self { receiver }
    }
}

impl Stream for ChunkStream {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.receiver.poll_recv(cx)
    }
}

fn pump_chunks(
    mut stream: NetworkStreamResponse,
    cancel: CancellationToken,
    sender: tokio::sync::mpsc::Sender<Result<Bytes, io::Error>>,
    eof_is_error: bool,
) {
    const EOF: &str = "the server closed the event stream";
    loop {
        if cancel.is_cancelled() {
            return;
        }
        match stream.next_chunk() {
            Ok(Some(chunk)) => {
                if sender.blocking_send(Ok(chunk)).is_err() {
                    return;
                }
            }
            Ok(None) => {
                if eof_is_error {
                    let _ = sender.blocking_send(Err(io::Error::other(EOF)));
                }
                return;
            }
            Err(error) => {
                let message = format!("event stream failed: {error}");
                let _ = sender.blocking_send(Err(io::Error::other(message)));
                return;
            }
        }
    }
}

/// Cancels the network read when the consumer drops the stream.
struct CancelStream<S> {
    inner: S,
    cancel: CancellationToken,
}

impl<S> CancelStream<S> {
    fn new(inner: S, cancel: CancellationToken) -> Self {
        Self { inner, cancel }
    }
}

impl<S: Stream + Unpin> Stream for CancelStream<S> {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

impl<S> Drop for CancelStream<S> {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Event-size accounting in front of the SSE parser.
///
/// `sse-stream` has no size limit of its own and the SDK's bounded wrapper is
/// crate-private, so this is the equivalent guard. It counts the field bytes of
/// the current event - the `data: ` prefix included - and resets on a blank line;
/// comments do not count. Counting the prefix makes it a strict ceiling on the
/// payload, so an event is never accepted beyond the configured size.
struct EventLimit {
    max_bytes: usize,
    retained: usize,
    line: usize,
    line_is_comment: bool,
    previous_was_cr: bool,
}

impl EventLimit {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            retained: 0,
            line: 0,
            line_is_comment: false,
            previous_was_cr: false,
        }
    }

    /// Account for one chunk; `false` means the event exceeded the limit.
    fn observe(&mut self, chunk: &[u8]) -> bool {
        for &byte in chunk {
            if self.previous_was_cr {
                self.previous_was_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            match byte {
                b'\r' => {
                    self.previous_was_cr = true;
                    if !self.finish_line() {
                        return false;
                    }
                }
                b'\n' => {
                    if !self.finish_line() {
                        return false;
                    }
                }
                _ => {
                    if self.line == 0 {
                        self.line_is_comment = byte == b':';
                    }
                    self.line = self.line.saturating_add(1);
                    if !self.within_limit() {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn finish_line(&mut self) -> bool {
        if self.line == 0 {
            self.retained = 0;
        } else if !self.line_is_comment {
            // The parser joins multiple data fields with a newline.
            self.retained = self.retained.saturating_add(self.line).saturating_add(1);
            if self.retained > self.max_bytes {
                return false;
            }
        }
        self.line = 0;
        self.line_is_comment = false;
        true
    }

    fn within_limit(&self) -> bool {
        self.retained.saturating_add(self.line) <= self.max_bytes
    }
}

#[derive(Debug)]
struct EventTooLarge {
    max_bytes: usize,
}

impl fmt::Display for EventTooLarge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SSE event exceeded the maximum size of {} bytes",
            self.max_bytes
        )
    }
}

impl std::error::Error for EventTooLarge {}

/// Chunk stream that fails once the current event exceeds `max_bytes`.
struct LimitedChunks<S> {
    inner: S,
    limit: EventLimit,
    failed: bool,
}

impl<S> LimitedChunks<S> {
    fn new(inner: S, max_bytes: usize) -> Self {
        Self {
            inner,
            limit: EventLimit::new(max_bytes),
            failed: false,
        }
    }
}

impl<S: Stream<Item = Result<Bytes, io::Error>> + Unpin> Stream for LimitedChunks<S> {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.failed {
            return Poll::Ready(None);
        }
        match Pin::new(&mut self.inner).poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                if self.limit.observe(&chunk) {
                    Poll::Ready(Some(Ok(chunk)))
                } else {
                    self.failed = true;
                    let error = EventTooLarge {
                        max_bytes: self.limit.max_bytes,
                    };
                    Poll::Ready(Some(Err(io::Error::other(error))))
                }
            }
            Poll::Ready(Some(Err(error))) => {
                self.failed = true;
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

fn bounded_events(
    chunks: BoxStream<'static, Result<Bytes, io::Error>>,
    max_event_bytes: usize,
) -> BoxStream<'static, Result<Sse, SseError>> {
    let limited: BoxStream<'static, Result<Bytes, io::Error>> =
        Box::pin(LimitedChunks::new(chunks, max_event_bytes));
    sse_stream::SseStream::from_bytes_stream(limited).boxed()
}

/// The SDK-facing HTTP backend for one host-bound module.
#[derive(Clone)]
pub(super) struct StreamableClient {
    module: ModuleClient,
    prepared: Arc<Prepared>,
    cancel: CancellationToken,
    /// Shared by every clone: the SDK reconnects through a cloned client, so the cap
    /// only works if all of them count against the same budget.
    listener_budget: Arc<Mutex<ListenerBudget>>,
}

impl StreamableClient {
    pub(super) fn new(module: ModuleClient, options: HttpOptions) -> Result<Self, String> {
        Ok(Self {
            module,
            prepared: Arc::new(prepare(options)?),
            cancel: CancellationToken::default(),
            listener_budget: Arc::new(Mutex::new(ListenerBudget::default())),
        })
    }

    fn endpoint(&self) -> &str {
        self.prepared.url.as_str()
    }

    pub(super) fn limits(&self) -> Limits {
        Limits {
            max_sse_event_bytes: self.prepared.max_response_bytes,
            max_json_bytes: self.prepared.max_response_bytes,
            max_error_bytes: self
                .prepared
                .max_response_bytes
                .min(ERROR_PREFIX_BYTES),
            max_in_flight_requests: self.prepared.max_in_flight_requests,
        }
    }

    /// Per-request child token: dropping the request cancels only its own IO.
    fn request_cancel(&self) -> CancellationToken {
        self.cancel.child()
    }

    fn base_request(&self, method: Method, url: &str) -> Result<NetworkRequest, Failure> {
        base_request(&self.prepared, method, url)
    }

    /// Apply SDK protocol headers, the session id and a last-event id.
    fn with_protocol_headers(
        mut request: NetworkRequest,
        session_id: Option<&str>,
        last_event_id: Option<&str>,
        custom_headers: &HashMap<HeaderName, HeaderValue>,
    ) -> Result<NetworkRequest, Failure> {
        for (name, value) in custom_headers {
            if !sdk_header_forwarded(name.as_str()) {
                continue;
            }
            let Ok(value) = value.to_str() else {
                continue;
            };
            request = request
                .header(name.as_str(), value)
                .map_err(Failure::network)?;
        }
        if let Some(session_id) = session_id {
            request = request
                .header(HEADER_SESSION_ID, session_id)
                .map_err(|_| Failure::protocol(UNUSABLE_SESSION_ID))?;
        }
        if let Some(last_event_id) = last_event_id {
            request = request
                .header(HEADER_LAST_EVENT_ID, last_event_id)
                .map_err(|_| Failure::protocol(UNUSABLE_EVENT_ID))?;
        }
        Ok(request)
    }

    fn post_request(
        &self,
        message: &ClientJsonRpcMessage,
        session_id: Option<&str>,
        custom_headers: &HashMap<HeaderName, HeaderValue>,
    ) -> Result<NetworkRequest, Failure> {
        let request = self.base_request(Method::POST, self.endpoint())?;
        let request = request.header(ACCEPT.as_str(), MCP_ACCEPT)?;
        let request = Self::with_protocol_headers(request, session_id, None, custom_headers)?;
        request.json(message).map_err(Failure::network)
    }

    pub(super) fn get_request(
        &self,
        session_id: Option<&str>,
        last_event_id: Option<&str>,
        custom_headers: &HashMap<HeaderName, HeaderValue>,
    ) -> Result<NetworkRequest, Failure> {
        let request = self.base_request(Method::GET, self.endpoint())?;
        let request = request.header(ACCEPT.as_str(), EVENT_STREAM_MIME_TYPE)?;
        Self::with_protocol_headers(request, session_id, last_event_id, custom_headers)
    }

    async fn post(
        &self,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        limits: Limits,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<Failure>> {
        let no_response = awaits_no_response(&message);
        let session_attached = session_id.is_some();
        let request = self
            .post_request(&message, session_id.as_deref(), &custom_headers)
            .map_err(client_error)?;
        let cancel = self.request_cancel();
        let mut guard = CancelOnDrop::new(cancel.clone());
        let stream = open_response(self.module.clone(), request, cancel.clone())
            .await
            .map_err(client_error)?;
        let status = stream.status;
        let response_headers = stream.headers.clone();
        let media = media_kind(header_str(&response_headers, "content-type"));
        let session = response_session(&response_headers);
        match route_post(status, media, no_response, session_attached) {
            PostRoute::Accepted => Ok(StreamableHttpPostResponse::Accepted),
            PostRoute::SessionExpired => Err(StreamableHttpError::SessionExpired),
            PostRoute::AuthRequired => Err(auth_required()),
            PostRoute::InsufficientScope => Err(insufficient_scope()),
            PostRoute::HttpStatus => Err(StreamableHttpError::HttpStatus(HttpStatusError::new(
                status.as_u16(),
                retry_after(&response_headers),
            ))),
            PostRoute::StatusError => {
                // A JSON body may still be a JSON-RPC error worth surfacing; it is read
                // through the error prefix ceiling, which is the one the configuration
                // advertises, and never quoted in errors.
                if media == MediaKind::Json {
                    let body = read_body(
                        stream,
                        limits.max_error_bytes,
                        Overflow::Truncate,
                        cancel.clone(),
                    )
                    .await
                    .map_err(StreamableHttpError::<Failure>::from)?;
                    if let Ok(error @ ServerJsonRpcMessage::Error(_)) =
                        serde_json::from_slice::<ServerJsonRpcMessage>(&body)
                    {
                        return Ok(StreamableHttpPostResponse::Json(error, session));
                    }
                }
                Err(status_error(status))
            }
            PostRoute::JsonBody => {
                let body = read_body(
                    stream,
                    limits.max_json_bytes,
                    Overflow::Reject,
                    cancel.clone(),
                )
                .await
                .map_err(StreamableHttpError::<Failure>::from)?;
                match serde_json::from_slice::<ServerJsonRpcMessage>(&body) {
                    Ok(message) => Ok(StreamableHttpPostResponse::Json(message, session)),
                    // The spec asks for 202 on these; a 200 with an empty or
                    // non-JSON body is the same thing said differently.
                    Err(_) if no_response => Ok(StreamableHttpPostResponse::Accepted),
                    Err(_) => Err(StreamableHttpError::UnexpectedServerResponse(
                        Cow::Borrowed("the response body is not a JSON-RPC message"),
                    )),
                }
            }
            PostRoute::SseBody => {
                guard.disarm();
                let events =
                    sse_response_stream(stream, limits.max_sse_event_bytes, false, cancel.clone());
                Ok(StreamableHttpPostResponse::Sse(events, session))
            }
            PostRoute::IgnoreBody => Ok(StreamableHttpPostResponse::Accepted),
            PostRoute::UnexpectedContentType => Err(StreamableHttpError::UnexpectedContentType(
                media_label(header_str(&response_headers, "content-type")),
            )),
        }
    }

    async fn listener(
        &self,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        max_sse_event_bytes: usize,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, StreamableHttpError<Failure>> {
        // Every reconnect the SDK issues comes back through here, so this is the only
        // place that can stop a server which accepts the GET and closes it immediately.
        // The SDK would retry that at full speed: a stream error reconnects without
        // consulting the retry policy, and a graceful close asks for `retry(0)`.
        //
        // Giving up costs this crate almost nothing. It registers MCP *tools* only:
        // `ClientCapabilities::default()` advertises no sampling, elicitation or roots,
        // and the handler is `ClientConfig`, whose notification callbacks are all empty.
        // The listener therefore carries no message this agent acts on, so dropping it
        // leaves tool calls (ordinary POSTs) fully working, while a hot reconnect loop
        // would burn a connection, a TLS handshake and a network slot every iteration.
        let admitted = {
            let mut budget = self
                .listener_budget
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            budget.admit()
        };
        if !admitted {
            return Err(StreamableHttpError::UnexpectedServerResponse(
                Cow::Borrowed("the server keeps closing the event stream; giving up"),
            ));
        }
        let session_attached = session_id.is_some();
        let request = self
            .get_request(
                session_id.as_deref(),
                last_event_id.as_deref(),
                &custom_headers,
            )
            .map_err(client_error)?;
        let cancel = self.request_cancel();
        let mut guard = CancelOnDrop::new(cancel.clone());
        let stream = open_response(self.module.clone(), request, cancel.clone())
            .await
            .map_err(client_error)?;
        let status = stream.status;
        let media = media_kind(header_str(&stream.headers, "content-type"));
        match route_get(status, media, session_attached) {
            GetRoute::Stream => {
                guard.disarm();
                let limit = max_sse_event_bytes.min(self.prepared.max_response_bytes);
                Ok(sse_response_stream(stream, limit, true, cancel.clone()))
            }
            GetRoute::Expired => Err(StreamableHttpError::SessionExpired),
            GetRoute::NotSupported => Err(StreamableHttpError::ServerDoesNotSupportSse),
            GetRoute::AuthRequired => Err(auth_required()),
            GetRoute::StatusError => Err(status_error(status)),
            GetRoute::UnexpectedContentType => Err(StreamableHttpError::UnexpectedContentType(
                media_label(header_str(&stream.headers, "content-type")),
            )),
        }
    }
}

impl StreamableHttpClient for StreamableClient {
    type Error = Failure;

    async fn post_message(
        &self,
        _uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<Self::Error>> {
        // `uri` and `auth_header` are ignored on purpose: the endpoint and every
        // credential come from `HttpOptions`, never from the SDK's own state.
        self.post(message, session_id, custom_headers, self.limits())
            .await
    }

    async fn post_message_with_max_sse_event_size(
        &self,
        _uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        max_sse_event_size: usize,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<Self::Error>> {
        let mut limits = self.limits();
        limits.max_sse_event_bytes = max_sse_event_size.min(limits.max_sse_event_bytes);
        self.post(message, session_id, custom_headers, limits).await
    }

    async fn post_message_with_response_limits(
        &self,
        _uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        limits: StreamableHttpResponseLimits,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<Self::Error>> {
        // The SDK may only shrink the host ceiling, never raise it.
        let limits = Limits {
            max_sse_event_bytes: limits
                .max_sse_event_size
                .min(self.prepared.max_response_bytes),
            max_json_bytes: limits
                .max_json_response_size
                .min(self.prepared.max_response_bytes),
            // Previously dropped here, which made `max_error_response_size` a dead knob
            // on this backend: the failure path below read up to the JSON ceiling
            // instead. Kept as the SDK's value so the configured prefix is what applies.
            max_error_bytes: limits
                .max_error_response_size
                .min(self.prepared.max_response_bytes)
                .min(ERROR_PREFIX_BYTES),
            max_in_flight_requests: self.prepared.max_in_flight_requests,
        };
        self.post(message, session_id, custom_headers, limits).await
    }

    async fn delete_session(
        &self,
        _uri: Arc<str>,
        session_id: Arc<str>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<(), StreamableHttpError<Self::Error>> {
        let request = self
            .base_request(Method::DELETE, self.endpoint())
            .map_err(client_error)?;
        let request = StreamableClient::with_protocol_headers(
            request,
            Some(session_id.as_ref()),
            None,
            &custom_headers,
        )
        .map_err(client_error)?;
        let cancel = self.request_cancel();
        let response = execute(self.module.clone(), request, cancel)
            .await
            .map_err(client_error)?;
        // A server without session support answers 405; that is not a failure.
        if response.status == StatusCode::METHOD_NOT_ALLOWED || response.status.is_success() {
            return Ok(());
        }
        Err(status_error(response.status))
    }

    async fn get_stream(
        &self,
        _uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, StreamableHttpError<Self::Error>> {
        self.listener(
            session_id,
            last_event_id,
            custom_headers,
            self.prepared.max_response_bytes,
        )
        .await
    }

    async fn get_stream_with_max_sse_event_size(
        &self,
        _uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        max_sse_event_size: usize,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, StreamableHttpError<Self::Error>> {
        self.listener(
            session_id,
            last_event_id,
            custom_headers,
            max_sse_event_size,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::NetworkErrorKind;

    fn options(url: &str) -> HttpOptions {
        HttpOptions {
            url: url.to_string(),
            headers: HeaderMap::new(),
            max_response_bytes: 1024 * 1024,
            max_in_flight_requests: 4,
        }
    }

    fn with_header(
        mut options: HttpOptions,
        name: &'static str,
        value: &'static str,
    ) -> HttpOptions {
        options
            .headers
            .insert(name, HeaderValue::from_static(value));
        options
    }

    #[test]
    fn endpoint_url_must_be_plain_https_without_credentials() {
        assert!(prepare(options("https://mcp.example/sse")).is_ok());
        for bad in [
            "http://user:pass@mcp.example/sse",
            "https://mcp.example/sse#fragment",
            "ftp://mcp.example/sse",
            "not a url",
            "",
        ] {
            assert!(prepare(options(bad)).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn zero_limits_are_refused() {
        let mut zero_bytes = options("https://mcp.example/sse");
        zero_bytes.max_response_bytes = 0;
        assert!(prepare(zero_bytes).is_err());

        let mut zero_requests = options("https://mcp.example/sse");
        zero_requests.max_in_flight_requests = 0;
        assert!(prepare(zero_requests).is_err());
    }

    #[test]
    fn user_headers_cannot_take_over_transport_or_protocol_names() {
        for reserved in [
            "accept",
            "content-encoding",
            "content-type",
            "expect",
            "host",
            "content-length",
            "mcp-session-id",
            "mcp-protocol-version",
            "mcp-param-key",
            "last-event-id",
        ] {
            let prepared = prepare(with_header(
                options("https://mcp.example/sse"),
                reserved,
                "x",
            ));
            assert!(prepared.is_err(), "{reserved} must be refused");
        }
        for allowed in ["authorization", "x-tenant", "cookie"] {
            let prepared = prepare(with_header(
                options("https://mcp.example/sse"),
                allowed,
                "x",
            ));
            assert!(prepared.is_ok(), "{allowed} must be accepted");
        }
    }

    #[test]
    fn only_the_protocol_version_is_forwarded_from_the_sdk() {
        assert!(sdk_header_forwarded("mcp-protocol-version"));
        assert!(sdk_header_forwarded("Mcp-Protocol-Version"));
        for dropped in [
            "authorization",
            "cookie",
            "mcp-session-id",
            "mcp-method",
            "mcp-name",
            "mcp-param-city",
            "x-mcp-param-city",
            "x-anything",
        ] {
            assert!(!sdk_header_forwarded(dropped), "{dropped} must be dropped");
        }
    }

    #[test]
    fn a_listener_budget_admits_a_bounded_number_of_attempts_per_window() {
        let mut budget = ListenerBudget::default();
        for attempt in 1..=MAX_LISTENER_ATTEMPTS_PER_WINDOW {
            assert!(budget.admit(), "attempt {attempt} must be admitted");
        }
        // The attempt after the cap is refused, so a server that closes every event
        // stream cannot be reconnected forever.
        assert!(!budget.admit());
        assert!(!budget.admit(), "a refusal must not extend the budget");
    }

    #[test]
    fn a_listener_budget_restarts_once_the_window_has_passed() {
        let mut budget = ListenerBudget::default();
        for _ in 0..MAX_LISTENER_ATTEMPTS_PER_WINDOW {
            assert!(budget.admit());
        }
        assert!(!budget.admit());
        // Age the window past its length instead of sleeping for a real minute.
        // `checked_sub` keeps the test from panicking on a machine whose uptime is
        // shorter than the window.
        let aged = Instant::now().checked_sub(RECONNECT_WINDOW);
        if let Some(aged) = aged {
            budget.window_start = Some(aged);
            assert!(budget.admit(), "a new window must restore the full budget");
        }
    }

    #[test]
    fn the_reconnect_policy_bounds_itself_and_backs_off() {
        use rmcp::transport::common::client_side_sse::SseRetryPolicy;
        let policy = BoundedReconnect;
        assert_eq!(policy.retry(0), Some(RECONNECT_BASE_DELAY));
        assert_eq!(
            policy.retry(1),
            Some(RECONNECT_BASE_DELAY.saturating_mul(2))
        );
        // The policy must stop itself: the SDK resets its own attempt counter on every
        // successful reconnect, so a bounded `max_times` would never be reached.
        assert_eq!(policy.retry(MAX_RECONNECT_RETRIES), None);
        assert_eq!(policy.retry(MAX_RECONNECT_RETRIES + 1), None);
    }

    #[test]
    fn media_kind_reads_the_essence_only() {
        assert_eq!(
            media_kind(Some("Application/JSON; charset=utf-8")),
            MediaKind::Json
        );
        assert_eq!(
            media_kind(Some("text/event-stream \t; charset=utf-8")),
            MediaKind::EventStream
        );
        assert_eq!(
            media_kind(Some("application/jsonx")),
            MediaKind::Unsupported
        );
        assert_eq!(
            media_kind(Some("text/event-streaming")),
            MediaKind::Unsupported
        );
        assert_eq!(media_kind(Some("text/html")), MediaKind::Unsupported);
        assert_eq!(media_kind(None), MediaKind::Unsupported);
    }

    #[test]
    fn media_label_keeps_only_safe_characters() {
        assert_eq!(
            media_label(Some("text/html; charset=utf-8")),
            Some("text/html".to_string())
        );
        assert_eq!(media_label(Some("<script>")), Some("script".to_string()));
        assert_eq!(media_label(Some("\u{4e2d}\u{6587}")), None);
        assert_eq!(media_label(None), None);
        let long = media_label(Some(&"a".repeat(200))).expect("label");
        assert_eq!(long.len(), 64);
    }

    #[test]
    fn post_routes_follow_the_status_and_media_matrix() {
        let json = MediaKind::Json;
        let sse = MediaKind::EventStream;
        let other = MediaKind::Unsupported;
        for (status, media, no_response, attached, expected) in [
            (202, json, false, false, PostRoute::Accepted),
            (204, other, false, true, PostRoute::Accepted),
            (200, json, false, false, PostRoute::JsonBody),
            (200, sse, false, false, PostRoute::SseBody),
            (200, other, true, false, PostRoute::IgnoreBody),
            (200, other, false, false, PostRoute::UnexpectedContentType),
            (401, json, false, false, PostRoute::AuthRequired),
            (403, json, false, false, PostRoute::InsufficientScope),
            (404, json, false, true, PostRoute::SessionExpired),
            (404, json, false, false, PostRoute::StatusError),
            (405, json, false, false, PostRoute::StatusError),
            (429, json, false, true, PostRoute::HttpStatus),
            (500, json, false, false, PostRoute::HttpStatus),
            (503, sse, false, false, PostRoute::HttpStatus),
        ] {
            let status = StatusCode::from_u16(status).expect("known status");
            assert_eq!(
                route_post(status, media, no_response, attached),
                expected,
                "HTTP {} {media:?} no_response={no_response} attached={attached}",
                status.as_u16()
            );
        }
    }

    #[test]
    fn get_routes_distinguish_missing_sessions_from_missing_sse() {
        let sse = MediaKind::EventStream;
        let json = MediaKind::Json;
        assert_eq!(route_get(StatusCode::OK, sse, true), GetRoute::Stream);
        assert_eq!(
            route_get(StatusCode::METHOD_NOT_ALLOWED, sse, true),
            GetRoute::NotSupported
        );
        assert_eq!(
            route_get(StatusCode::NOT_FOUND, sse, true),
            GetRoute::Expired
        );
        assert_eq!(
            route_get(StatusCode::NOT_FOUND, sse, false),
            GetRoute::StatusError
        );
        assert_eq!(
            route_get(StatusCode::UNAUTHORIZED, sse, false),
            GetRoute::AuthRequired
        );
        assert_eq!(
            route_get(StatusCode::OK, json, false),
            GetRoute::UnexpectedContentType
        );
        assert_eq!(
            route_get(StatusCode::OK, MediaKind::Unsupported, false),
            GetRoute::UnexpectedContentType
        );
    }

    #[test]
    fn messages_that_await_no_reply_are_recognised() {
        let request = ClientJsonRpcMessage::request(
            rmcp::model::ClientRequest::PingRequest(rmcp::model::PingRequest::default()),
            rmcp::model::RequestId::Number(1),
        );
        assert!(!awaits_no_response(&request));
        let error =
            ClientJsonRpcMessage::error(rmcp::model::ErrorData::internal_error("test", None), None);
        assert!(awaits_no_response(&error));
    }

    #[test]
    fn session_ids_from_the_server_are_bounded_and_printable() {
        let mut headers = HeaderMap::new();
        assert_eq!(response_session(&headers), None);
        headers.insert(HEADER_SESSION_ID, HeaderValue::from_static("abc123"));
        assert_eq!(response_session(&headers), Some("abc123".to_string()));
        headers.insert(HEADER_SESSION_ID, HeaderValue::from_static(""));
        assert_eq!(response_session(&headers), None);
        let long = HeaderValue::from_str(&"a".repeat(MAX_SESSION_ID_BYTES + 1)).expect("value");
        headers.insert(HEADER_SESSION_ID, long);
        assert_eq!(response_session(&headers), None);
    }

    #[test]
    fn retry_after_is_kept_only_when_short_and_utf8() {
        let mut headers = HeaderMap::new();
        assert_eq!(retry_after(&headers), None);
        headers.insert(RETRY_AFTER, HeaderValue::from_static("120"));
        assert_eq!(retry_after(&headers), Some("120".to_string()));
        let long = HeaderValue::from_str(&"9".repeat(MAX_RETRY_AFTER_BYTES + 1)).expect("value");
        headers.insert(RETRY_AFTER, long);
        assert_eq!(retry_after(&headers), None);
    }

    #[test]
    fn transport_failures_say_what_failed_without_the_endpoint() {
        let failure = Failure::network(NetworkError::new(
            NetworkErrorKind::Connect,
            "network connection failed",
        ));
        let text = failure.to_string();
        assert_eq!(text, "mcp http transport: network connection failed");
        assert!(!text.contains("example"));
        assert_eq!(
            status_error(StatusCode::BAD_GATEWAY).to_string(),
            "unexpected server response: HTTP 502"
        );
    }

    #[test]
    fn event_limit_counts_payload_and_ignores_comments() {
        let mut limit = EventLimit::new(24);
        // A comment line and the blank line after it reset the running total.
        assert!(limit.observe(b": keep-alive is long\r\n\r\n"));
        assert!(limit.observe(b"data: 1234\n"));
        assert!(limit.observe(b"data: 5678\n"));
        assert!(
            !limit.observe(b"data: 9\n"),
            "the joined payload exceeds 24"
        );
    }

    #[test]
    fn event_limit_rejects_an_unterminated_event_over_the_limit() {
        let mut limit = EventLimit::new(10);
        assert!(limit.observe(b"data: aaa"));
        assert!(!limit.observe(b"aa"));
    }

    #[test]
    fn event_limit_starts_a_new_event_after_a_blank_line() {
        let mut limit = EventLimit::new(12);
        assert!(limit.observe(b"data: 12345\n\n"));
        assert!(limit.observe(b"data: 12345\n\n"));
    }
}

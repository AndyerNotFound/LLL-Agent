//! Mock-server coverage for the MCP HTTP transports.
//!
//! The tests next to each transport cover the pure decisions: header policy, media
//! types, status routing, endpoint resolution. These tests drive the same code
//! through the real network binder, a real socket and the real `spawn_blocking`
//! bridge, which is where a header, a limit or a request count could silently
//! drift away from those pure rules.
//!
//! Every case runs against the bounded std-only mock server in
//! `tests/support/network_server.rs`: one request per connection, so "the POST was
//! sent once" is observable as a connection count.

#[path = "../../tests/support/network_server.rs"]
mod network_server;

use super::http::{
    HttpOptions, StreamableClient, ERROR_PREFIX_BYTES, MAX_LISTENER_ATTEMPTS_PER_WINDOW,
};
use crate::network::header::{HeaderMap, HeaderValue};
use crate::network::{ModuleClient, ModuleConfig, NetworkClient, NetworkConfig};
use network_server::{MockServer, Reply};
use rmcp::model::{
    ClientJsonRpcMessage, ClientRequest, PingRequest, RequestId, ServerJsonRpcMessage,
};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClient, StreamableHttpError, StreamableHttpPostResponse,
};
use std::collections::HashMap;
use std::time::Duration;

const PING: &str = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
}

fn module() -> ModuleClient {
    let mut config = NetworkConfig::default();
    config
        .modules
        .insert("mcp".to_string(), ModuleConfig::tool());
    NetworkClient::new(config)
        .expect("network client")
        .tool_module("mcp")
        .expect("tool module")
}

fn options(url: String) -> HttpOptions {
    HttpOptions {
        url,
        headers: HeaderMap::new(),
        max_response_bytes: 64 * 1024,
        max_in_flight_requests: 2,
    }
}

fn client(url: String, headers: HeaderMap) -> StreamableClient {
    let mut options = options(url);
    options.headers = headers;
    StreamableClient::new(module(), options).expect("transport client")
}

fn ping() -> ClientJsonRpcMessage {
    ClientJsonRpcMessage::request(
        ClientRequest::PingRequest(PingRequest::default()),
        RequestId::Number(1),
    )
}

#[test]
fn accepted_answers_send_only_the_configured_headers() {
    let server = MockServer::spawn(|_, _| Reply::status(202));
    let mut headers = HeaderMap::new();
    headers.insert("authorization", HeaderValue::from_static("Bearer token"));
    headers.insert("x-tenant", HeaderValue::from_static("acme"));
    let client = client(server.url("/mcp"), headers);

    let response = runtime()
        .block_on(client.post_message(
            "http://ignored.example/mcp".into(),
            ping(),
            None,
            None,
            HashMap::new(),
        ))
        .expect("a 202 must be accepted");

    assert!(matches!(response, StreamableHttpPostResponse::Accepted));
    let requests = server.requests();
    assert_eq!(requests.len(), 1, "one POST, never a replay");
    let request = &requests[0];
    assert_eq!(request.method, "POST");
    // The endpoint came from HttpOptions, not from the uri the SDK supplied.
    assert_eq!(request.origin_target(), "/mcp");
    assert_eq!(request.header("authorization"), Some("Bearer token"));
    assert_eq!(request.header("x-tenant"), Some("acme"));
    assert_eq!(
        request.header("accept"),
        Some("text/event-stream, application/json")
    );
    assert_eq!(request.header("mcp-session-id"), None);
    assert!(request.body_text().contains("\"ping\""));
}

#[test]
fn a_json_answer_keeps_the_server_session_id() {
    let server = MockServer::spawn(|_, _| {
        Reply::with_headers(
            200,
            &[
                ("content-type", "application/json"),
                ("mcp-session-id", "sess-1"),
            ],
            PING.as_bytes(),
        )
    });
    let client = client(server.url("/mcp"), HeaderMap::new());

    let response = runtime()
        .block_on(client.post_message(
            "http://ignored.example/mcp".into(),
            ping(),
            None,
            None,
            HashMap::new(),
        ))
        .expect("a JSON answer must be accepted");

    match response {
        StreamableHttpPostResponse::Json(ServerJsonRpcMessage::Response(_), session) => {
            assert_eq!(session.as_deref(), Some("sess-1"));
        }
        other => panic!("unexpected response: {other:?}"),
    }
}

#[test]
fn an_unexpected_content_type_is_refused_without_the_body() {
    let server = MockServer::spawn(|_, _| {
        Reply::with_headers(
            200,
            &[("content-type", "text/html")],
            b"<html>not mcp</html>",
        )
    });
    let client = client(server.url("/mcp"), HeaderMap::new());

    let outcome = runtime().block_on(client.post_message(
        "http://ignored.example/mcp".into(),
        ping(),
        None,
        None,
        HashMap::new(),
    ));

    match outcome {
        Err(StreamableHttpError::UnexpectedContentType(label)) => {
            assert_eq!(label.as_deref(), Some("text/html"));
        }
        Err(other) => panic!("unexpected error: {other}"),
        Ok(_) => panic!("an HTML answer must not be accepted"),
    }
}

/// The configured error-body prefix must be what the failure path reads. Before this was
/// wired, `max_error_response_size` was set on the SDK config but dropped when the backend
/// built its own `Limits`, so a failure read up to the JSON ceiling instead — a knob that
/// documented 8 KiB while the code used 1 MiB.
#[test]
fn a_failure_body_is_read_through_the_error_prefix_ceiling() {
    // Well over the 8 KiB prefix, well under the 1 MiB JSON ceiling the client uses.
    let body = vec![b'x'; 64 * 1024];
    let server = MockServer::spawn(move |_, _| {
        Reply::with_headers(400, &[("content-type", "application/json")], &body)
    });
    let client = client(server.url("/mcp"), HeaderMap::new());

    let outcome = runtime().block_on(client.post_message(
        "http://ignored.example/mcp".into(),
        ping(),
        None,
        None,
        HashMap::new(),
    ));

    // A 400 with a JSON body that is not a JSON-RPC error is a status failure, and its
    // text never carries the body. The point is that reading it stops at the prefix
    // instead of buffering the whole body.
    match outcome {
        Err(StreamableHttpError::UnexpectedServerResponse(_)) => {}
        Err(other) => panic!("unexpected error: {other}"),
        Ok(_) => panic!("a 400 must not be accepted"),
    }
    let limits = client.limits();
    assert_eq!(
        limits.max_error_bytes, ERROR_PREFIX_BYTES,
        "the backend must carry the configured prefix, not the JSON ceiling"
    );
    assert!(
        limits.max_error_bytes < limits.max_json_bytes,
        "the prefix must be the smaller of the two, or it bounds nothing"
    );
}

#[test]
fn an_expired_session_fails_the_single_post() {
    let server = MockServer::spawn(|_, _| Reply::status(404));
    let client = client(server.url("/mcp"), HeaderMap::new());

    let outcome = runtime().block_on(client.post_message(
        "http://ignored.example/mcp".into(),
        ping(),
        Some("sess-1".into()),
        None,
        HashMap::new(),
    ));

    match outcome {
        Err(StreamableHttpError::SessionExpired) => {}
        Err(other) => panic!("unexpected error: {other}"),
        Ok(_) => panic!("a 404 on an attached session is not a success"),
    }
    assert_eq!(server.hits(), 1, "the POST must not be replayed");
}

#[test]
fn a_server_without_sse_is_reported() {
    let server = MockServer::spawn(|_, _| Reply::status(405));
    let client = client(server.url("/mcp"), HeaderMap::new());

    let outcome = runtime().block_on(client.get_stream(
        "http://ignored.example/mcp".into(),
        None,
        None,
        None,
        HashMap::new(),
    ));

    match outcome {
        Err(StreamableHttpError::ServerDoesNotSupportSse) => {}
        Err(other) => panic!("unexpected error: {other}"),
        Ok(_) => panic!("a 405 GET must not yield a stream"),
    }
}

#[test]
fn a_forged_protocol_header_is_refused_before_anything_is_sent() {
    let server = MockServer::spawn(|_, _| Reply::status(202));
    let mut headers = HeaderMap::new();
    headers.insert("mcp-session-id", HeaderValue::from_static("forged"));
    let mut options = options(server.url("/mcp"));
    options.headers = headers;

    let refused = StreamableClient::new(module(), options);

    match refused {
        Err(message) => assert!(message.contains("mcp-session-id"), "{message}"),
        Ok(_) => panic!("a forged session id must be refused"),
    }
    assert_eq!(
        server.quiet(Duration::from_millis(50)),
        0,
        "nothing was sent"
    );
}

/// The SDK reconnects a listener GET on its own and has no cap of its own, so a server
/// that keeps closing the stream must be stopped by the transport backend. Every attempt
/// costs one connection, which the mock server counts.
#[test]
fn repeated_listener_attempts_are_capped_and_stop_reaching_the_server() {
    let server = MockServer::spawn(|_, _| {
        Reply::with_headers(200, &[("content-type", "text/event-stream")], b"")
    });
    let client = client(server.url("/mcp"), HeaderMap::new());
    let runtime = runtime();

    let mut refused = None;
    for attempt in 1..=MAX_LISTENER_ATTEMPTS_PER_WINDOW + 1 {
        let outcome = runtime.block_on(client.get_stream(
            "http://ignored.example/mcp".into(),
            None,
            None,
            None,
            HashMap::new(),
        ));
        match outcome {
            Ok(_) => {}
            Err(error) => {
                refused = Some((attempt, error));
                break;
            }
        }
    }

    let (refused_at, error) = refused.expect("the cap must eventually refuse an attempt");
    assert_eq!(
        refused_at,
        MAX_LISTENER_ATTEMPTS_PER_WINDOW + 1,
        "the refusal must come exactly one attempt after the cap"
    );
    assert!(
        matches!(error, StreamableHttpError::UnexpectedServerResponse(_)),
        "a refused attempt must surface as a terminal transport error, got {error:?}"
    );
    // A refused attempt must not open a connection, so the server saw only the admitted
    // ones. Without the cap this count would keep growing for as long as the test runs.
    assert_eq!(
        server.quiet(Duration::from_millis(50)),
        MAX_LISTENER_ATTEMPTS_PER_WINDOW as usize,
        "a refused attempt must never reach the server"
    );
}

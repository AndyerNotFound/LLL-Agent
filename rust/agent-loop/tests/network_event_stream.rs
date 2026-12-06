#[path = "support/network_server.rs"]
mod network_server;

use lll_agent_loop::network::{Method, ModuleConfig, NetworkErrorKind};
use lll_agent_loop::{CancellationToken, NetworkClient, NetworkConfig, NetworkRequest};
use network_server::{MockServer, Reply};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

fn network(mut config: NetworkConfig) -> lll_agent_loop::ModuleClient {
    config.modules.insert("events".into(), ModuleConfig::tool());
    NetworkClient::new(config)
        .unwrap()
        .tool_module("events")
        .unwrap()
}

#[test]
fn event_connections_have_per_chunk_not_cumulative_body_limits() {
    let body = "data: small event\n\n".repeat(100);
    let expected = body.as_bytes().to_vec();
    let server = MockServer::spawn(move |_, _| {
        Reply::with_headers(
            200,
            &[("content-type", "text/event-stream")],
            body.as_bytes(),
        )
    });
    let mut config = NetworkConfig::default();
    config.limits.max_response_bytes = 32;
    config.io.download_buffer_bytes = 16;
    let module = network(config);
    let request = NetworkRequest::new(Method::GET, &server.base_url()).unwrap();
    let mut response = module
        .open_event_stream(request.clone(), &CancellationToken::default())
        .unwrap();
    let mut actual = Vec::new();
    while let Some(chunk) = response.next_chunk().unwrap() {
        assert!(chunk.len() <= 16);
        actual.extend_from_slice(&chunk);
    }
    assert_eq!(actual, expected);
    let error = module
        .open_stream(request, &CancellationToken::default())
        .unwrap_err();
    assert_eq!(error.kind, NetworkErrorKind::ResponseTooLarge);
}

#[test]
fn event_stream_api_does_not_relax_json_response_limits_or_allow_collecting_events() {
    let server = MockServer::spawn(|_, index| {
        if index == 0 {
            Reply::with_headers(200, &[("content-type", "application/json")], &[b'x'; 128])
        } else {
            Reply::with_headers(
                200,
                &[("content-type", "text/event-stream")],
                b"data: event\n\n",
            )
        }
    });
    let mut config = NetworkConfig::default();
    config.limits.max_response_bytes = 32;
    let module = network(config);
    let request = NetworkRequest::new(Method::GET, &server.base_url()).unwrap();
    assert_eq!(
        module
            .open_event_stream(request.clone(), &CancellationToken::default())
            .unwrap_err()
            .kind,
        NetworkErrorKind::ResponseTooLarge
    );
    let response = module
        .open_event_stream(request, &CancellationToken::default())
        .unwrap();
    assert_eq!(
        response.collect().unwrap_err().kind,
        NetworkErrorKind::InvalidRequest
    );
}

#[test]
fn event_connection_survives_the_ordinary_request_deadline_and_still_cancels() {
    let (release, gate) = mpsc::channel();
    let gate = Arc::new(Mutex::new(gate));
    let server = MockServer::spawn(move |_, _| {
        Reply::gated(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: first\n\n",
        b"data: last\n\n", gate.clone())
    });
    let mut config = NetworkConfig::default();
    config.limits.request_timeout_millis = 100;
    config.limits.total_timeout_millis = 200;
    config.io.event_stream_lifetime_millis = 2_000;
    config.io.stream_idle_timeout_millis = 1_000;
    let token = CancellationToken::default();
    let mut response = network(config)
        .open_event_stream(
            NetworkRequest::new(Method::GET, &server.base_url()).unwrap(),
            &token,
        )
        .unwrap();
    assert!(response.next_chunk().unwrap().is_some());
    std::thread::sleep(Duration::from_millis(250));
    release.send(()).unwrap();
    assert!(response.next_chunk().unwrap().is_some());
    token.cancel();
    assert_eq!(
        response.next_chunk().unwrap_err().kind,
        NetworkErrorKind::Cancelled
    );
}

#[path = "support/network_server.rs"]
mod network_server;

use lll_agent_loop::network::{Method, NetworkErrorKind, RetryErrorKind};
use lll_agent_loop::{
    CancellationToken, ModuleClient, NetworkClient, NetworkConfig, NetworkRequest,
};
use network_server::{MockServer, Reply};
use serde::ser::{Error as _, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::json;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

fn model(config: NetworkConfig) -> ModuleClient {
    NetworkClient::new(config)
        .unwrap()
        .agent_module("model")
        .unwrap()
}

fn get(server: &MockServer) -> NetworkRequest {
    NetworkRequest::new(Method::GET, &server.base_url()).unwrap()
}

struct GatedJson {
    credit: Mutex<mpsc::Receiver<()>>,
    text: String,
}

impl Serialize for GatedJson {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(2))?;
        sequence.serialize_element(&self.text)?;
        self.credit
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| S::Error::custom("no outbound chunk arrived while encoding"))?;
        sequence.serialize_element("tail")?;
        sequence.end()
    }
}

#[test]
fn sends_chunked_json_before_serialization_finishes() {
    let (notify, credit) = mpsc::channel();
    let server = MockServer::on_first_upload_chunk(notify, |_, _| Reply::text(200, "ok"));
    let mut settings = NetworkConfig::default();
    settings.io.worker_threads = 1;
    settings.io.upload_buffer_bytes = 8;
    let model = model(settings);
    let value = GatedJson {
        credit: Mutex::new(credit),
        text: "水妖".repeat(30),
    };
    let request = NetworkRequest::new(Method::POST, &server.base_url())
        .unwrap()
        .json_stream(value)
        .unwrap();
    let result = model
        .execute(request, &CancellationToken::default())
        .unwrap();
    assert_eq!(result.text().unwrap(), "ok");
    let requests = server.requests();
    assert_eq!(requests[0].header("transfer-encoding"), Some("chunked"));
    assert!(requests[0].header("content-length").is_none());
    assert_eq!(requests[0].header("content-type"), Some("application/json"));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&requests[0].body).unwrap(),
        json!(["水妖".repeat(30), "tail"])
    );
}

#[test]
fn response_exposes_only_the_configured_chunk_size_before_eof() {
    let (release, gate) = mpsc::channel();
    let gate = Arc::new(Mutex::new(gate));
    let server = MockServer::spawn(move |_, _| {
        Reply::gated(
            b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nfirst",
            b" late",
            gate.clone(),
        )
    });
    let mut settings = NetworkConfig::default();
    settings.io.download_buffer_bytes = 2;
    let mut response = model(settings)
        .open_stream(get(&server), &CancellationToken::default())
        .unwrap();
    let mut prefix = Vec::new();
    while prefix.len() < 5 {
        let chunk = response.next_chunk().unwrap().unwrap();
        assert!((1..=2).contains(&chunk.len()));
        prefix.extend_from_slice(&chunk);
    }
    assert_eq!(prefix, b"first");
    release.send(()).unwrap();
    assert_eq!(response.collect().unwrap().body, b" late");
}

#[test]
fn enforces_upload_limits_for_buffered_and_streamed_bodies() {
    let server = MockServer::spawn(|_, _| Reply::text(200, "unexpected"));
    let mut settings = NetworkConfig::default();
    settings.limits.max_request_bytes = 16;
    settings.io.upload_buffer_bytes = 4;
    let model = model(settings);
    let request = NetworkRequest::new(Method::POST, &server.base_url()).unwrap();
    let token = CancellationToken::default();
    let buffered = model
        .execute(request.clone().json(&"x".repeat(32)).unwrap(), &token)
        .unwrap_err();
    assert_eq!(buffered.kind, NetworkErrorKind::RequestTooLarge);
    assert_eq!(buffered.attempts, 0);
    let streamed = model
        .execute(request.json_stream("x".repeat(32)).unwrap(), &token)
        .unwrap_err();
    assert_eq!(streamed.kind, NetworkErrorKind::RequestTooLarge);
    assert_eq!(streamed.attempts, 1);
}

#[test]
fn response_limit_is_cumulative_and_failure_stays_visible() {
    let server = MockServer::spawn(|_, _| Reply::chunked(200, &[b"1234", b"5678"]));
    let mut settings = NetworkConfig::default();
    settings.limits.max_response_bytes = 7;
    settings.io.download_buffer_bytes = 2;
    let mut response = model(settings)
        .open_stream(get(&server), &CancellationToken::default())
        .unwrap();
    let mut received = Vec::new();
    let error = loop {
        match response.next_chunk() {
            Ok(Some(chunk)) => received.extend_from_slice(&chunk),
            Ok(None) => panic!("oversized stream ended successfully"),
            Err(error) => break error,
        }
    };
    assert_eq!(received, b"1234567");
    assert_eq!(error.kind, NetworkErrorKind::ResponseTooLarge);
    assert_eq!(response.next_chunk().unwrap_err().kind, error.kind);
    assert_eq!(response.collect().unwrap_err().kind, error.kind);
}

#[test]
fn dropped_body_frees_capacity_and_waiting_requests_respect_their_deadline() {
    let (release, gate) = mpsc::channel();
    let gate = Arc::new(Mutex::new(gate));
    let held = MockServer::spawn(move |_, _| {
        Reply::gated(
            b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\na",
            b"bcdef",
            gate.clone(),
        )
    });
    let probe = MockServer::spawn(|_, _| Reply::text(200, "new"));
    let mut settings = NetworkConfig::default();
    settings.io.max_in_flight_requests = 1;
    let model = model(settings);
    let token = CancellationToken::default();
    let response = model.open_stream(get(&held), &token).unwrap();
    let short = token.with_timeout(Duration::from_millis(80));
    let error = model.open_stream(get(&probe), &short).unwrap_err();
    assert_eq!(error.kind, NetworkErrorKind::DeadlineExceeded);
    assert_eq!(error.attempts, 0);
    assert_eq!(probe.hits(), 0);
    drop(response);
    let _ = release.send(());
    assert_eq!(model.execute(get(&probe), &token).unwrap().body, b"new");
}

#[test]
fn cancelled_and_idle_body_reads_fail_without_replaying_the_response() {
    for cancel in [true, false] {
        let (release, gate) = mpsc::channel();
        let gate = Arc::new(Mutex::new(gate));
        let server = MockServer::spawn(move |_, _| {
            Reply::gated(
                b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\na",
                b"bcdef",
                gate.clone(),
            )
        });
        let mut settings = NetworkConfig::default();
        settings.io.stream_idle_timeout_millis = if cancel { 2_000 } else { 100 };
        settings
            .modules
            .get_mut("model")
            .unwrap()
            .retry
            .retry_errors
            .push(RetryErrorKind::ResponseBody);
        let model = model(settings);
        let parent = CancellationToken::default();
        let mut response = model.open_stream(get(&server), &parent.child()).unwrap();
        assert_eq!(&response.next_chunk().unwrap().unwrap()[..], b"a");
        let error = if cancel {
            std::thread::scope(|scope| {
                let (start, wait) = mpsc::channel();
                let reader = scope.spawn(move || {
                    start.send(()).unwrap();
                    response.next_chunk().unwrap_err()
                });
                wait.recv().unwrap();
                parent.cancel();
                reader.join().unwrap()
            })
        } else {
            response.next_chunk().unwrap_err()
        };
        let _ = release.send(());
        assert_eq!(
            error.kind,
            if cancel {
                NetworkErrorKind::Cancelled
            } else {
                NetworkErrorKind::Timeout
            }
        );
        assert_eq!(error.attempts, 1);
        assert_eq!(server.hits(), 1);
    }
}

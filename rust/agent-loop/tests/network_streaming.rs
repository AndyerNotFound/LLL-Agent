//! Transport-level streaming: bytes must reach the caller before the body ends,
//! and a partially delivered response must never be replayed.
#[path = "support/network_server.rs"]
mod network_server;

use lll_agent_loop::network::{
    Method, ModuleConfig, NetworkClient, NetworkConfig, NetworkError, NetworkErrorKind,
    NetworkRequest,
};
use lll_agent_loop::CancellationToken;
use network_server::{MockServer, Reply};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

const BODY: &str = "data: first\n\ndata: second\n\n";

fn client(modules: &[(&str, ModuleConfig)], trusted: bool) -> NetworkClient {
    let mut config = NetworkConfig {
        strict_security: trusted,
        trusted_http_hosts: vec!["127.0.0.1".into()],
        ..NetworkConfig::default()
    };
    for (id, module) in modules {
        config.modules.insert((*id).to_string(), module.clone());
    }
    NetworkClient::new(config).expect("network client")
}

fn event_stream() -> Reply {
    Reply::with_headers(
        200,
        &[("content-type", "text/event-stream")],
        BODY.as_bytes(),
    )
}

/// A gated server: it sends the head and one event, then blocks until the test
/// releases it before sending the rest. A buffering client can never observe the
/// first event early, so the assertion is a real ordering proof, not a timing guess.
fn gated_server(released: mpsc::Receiver<()>) -> (String, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .expect("write timeout");
        let mut head = [0_u8; 2048];
        let _ = stream.read(&mut head);
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n",
            )
            .expect("head");
        stream
            .write_all(b"d\r\ndata: first\n\n\r\n")
            .expect("first chunk");
        stream.flush().expect("flush");
        // Hold the rest of the body until the caller proves it saw the first part.
        let _ = released.recv_timeout(Duration::from_secs(5));
        let _ = stream.write_all(b"e\r\ndata: second\n\n\r\n0\r\n\r\n");
        let _ = stream.flush();
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn success_chunks_are_delivered_before_the_body_completes() {
    let (release, released) = mpsc::channel::<()>();
    let (base, server) = gated_server(released);
    let module = client(&[("model", ModuleConfig::agent())], true)
        .agent_module("model")
        .unwrap();
    let request = NetworkRequest::new(Method::POST, &format!("{base}/v1/chat"))
        .unwrap()
        .json(&serde_json::json!({"stream": true}))
        .unwrap();
    let seen = std::sync::Mutex::new(String::new());
    let response = module
        .execute_streaming(request, &CancellationToken::default(), &mut |chunk| {
            seen.lock()
                .unwrap()
                .push_str(std::str::from_utf8(chunk).unwrap());
            // The server is still holding the rest of the body here. If the
            // transport buffered, this callback could not run yet and the server
            // would never be released, so the call would time out instead.
            let _ = release.send(());
            Ok(())
        })
        .expect("stream completes");
    server.join().expect("server thread");
    assert!(response.status.is_success());
    assert!(
        response.body.is_empty(),
        "a streamed response must not also be buffered"
    );
    assert_eq!(seen.lock().unwrap().as_str(), BODY);
}

#[test]
fn non_success_responses_are_buffered_and_never_call_back() {
    let server = MockServer::spawn(|_, _| Reply::text(429, "slow down"));
    let module = client(&[("model", ModuleConfig::agent())], true)
        .agent_module("model")
        .unwrap();
    let request = NetworkRequest::new(Method::POST, &server.url("/v1/chat"))
        .unwrap()
        .json(&serde_json::json!({"stream": true}))
        .unwrap();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let response = module
        .execute_streaming(request, &CancellationToken::default(), &mut |_chunk| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        })
        .expect("non-2xx is still a response");
    assert_eq!(response.status.as_u16(), 429);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(std::str::from_utf8(&response.body).unwrap(), "slow down");
}

#[test]
fn a_delivered_stream_is_never_retried_even_when_opted_in_to_idempotency() {
    // The first connection sends a partial event then closes; the body never ends
    // cleanly. Re-sending would duplicate the bytes the caller already rendered.
    let server = MockServer::spawn(|_, _| {
        Reply::Raw(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n5\r\ndata:\r\n".to_vec())
    });
    let module = client(&[("model", ModuleConfig::agent())], true)
        .agent_module("model")
        .unwrap();
    let request = NetworkRequest::new(Method::POST, &server.url("/v1/chat"))
        .unwrap()
        .json(&serde_json::json!({"stream": true}))
        .unwrap()
        .with_idempotency_key("lll-test-stable-key")
        .unwrap()
        .with_attempt_limit(3)
        .unwrap();
    let error = module
        .execute_streaming(request, &CancellationToken::default(), &mut |_chunk| Ok(()))
        .expect_err("truncated chunked body fails");
    assert_eq!(error.kind, NetworkErrorKind::ResponseBody);
    assert!(error.response_started());
    assert!(
        !error.request_was_not_sent(),
        "bytes were delivered, so failover is not allowed"
    );
    assert_eq!(server.hits(), 1, "a partial stream must not be replayed");
}

#[test]
fn callback_errors_stop_reading_and_are_not_retried() {
    let server = MockServer::spawn(|_, _| event_stream());
    let module = client(&[("model", ModuleConfig::agent())], true)
        .agent_module("model")
        .unwrap();
    let request = NetworkRequest::new(Method::POST, &server.url("/v1/chat"))
        .unwrap()
        .json(&serde_json::json!({"stream": true}))
        .unwrap()
        .with_attempt_limit(3)
        .unwrap();
    let error = module
        .execute_streaming(request, &CancellationToken::default(), &mut |_chunk| {
            Err(NetworkError::new(
                NetworkErrorKind::ResponseBody,
                "caller rejected the chunk",
            ))
        })
        .expect_err("callback error propagates");
    assert_eq!(error.to_string(), "caller rejected the chunk");
    assert_eq!(server.hits(), 1);
}

#[test]
fn attempt_limit_bounds_real_sends_for_buffered_and_streamed_calls() {
    let server = MockServer::spawn(|_, _| Reply::status(503));
    let network = client(&[("model", ModuleConfig::agent())], true);
    let module = network.agent_module("model").unwrap();

    let buffered = NetworkRequest::new(Method::POST, &server.url("/v1/chat"))
        .unwrap()
        .json(&serde_json::json!({"stream": false}))
        .unwrap()
        .with_idempotency_key("lll-test-buffered")
        .unwrap()
        .with_attempt_limit(2)
        .unwrap();
    let response = module
        .execute(buffered, &CancellationToken::default())
        .expect("503 is a response");
    assert_eq!(response.status.as_u16(), 503);
    assert_eq!(response.attempts, 2, "the cap must bound retries");
    assert_eq!(server.hits(), 2);

    let streamed = NetworkRequest::new(Method::POST, &server.url("/v1/chat"))
        .unwrap()
        .json(&serde_json::json!({"stream": true}))
        .unwrap()
        .with_idempotency_key("lll-test-streamed")
        .unwrap()
        .with_attempt_limit(1)
        .unwrap();
    let response = module
        .execute_streaming(
            streamed,
            &CancellationToken::default(),
            &mut |_chunk| Ok(()),
        )
        .expect("503 is a response");
    assert_eq!(response.attempts, 1);
    assert_eq!(server.hits(), 3, "only one additional send");
}

#[test]
fn oversized_and_cancelled_streams_fail_without_replay() {
    let server = MockServer::spawn(|_, _| {
        Reply::with_headers(200, &[("content-length", "999999999")], b"data: x")
    });
    let module = client(&[("model", ModuleConfig::agent())], true)
        .agent_module("model")
        .unwrap();
    let request = NetworkRequest::new(Method::POST, &server.url("/v1/chat"))
        .unwrap()
        .json(&serde_json::json!({"stream": true}))
        .unwrap();
    let error = module
        .execute_streaming(request, &CancellationToken::default(), &mut |_| Ok(()))
        .expect_err("declared length exceeds the ceiling");
    assert_eq!(error.kind, NetworkErrorKind::ResponseTooLarge);
    assert_eq!(server.hits(), 1);

    let cancelled = CancellationToken::default();
    cancelled.cancel();
    let request = NetworkRequest::new(Method::POST, &server.url("/v1/chat"))
        .unwrap()
        .json(&serde_json::json!({"stream": true}))
        .unwrap();
    let error = module
        .execute_streaming(request, &cancelled, &mut |_| Ok(()))
        .expect_err("cancelled before sending");
    assert_eq!(error.kind, NetworkErrorKind::Cancelled);
    assert_eq!(server.hits(), 1, "nothing new was sent");
}

#[test]
fn streaming_respects_the_module_proxy_and_strict_policy() {
    let proxy = MockServer::spawn(|_, _| event_stream());
    let mut module_config = ModuleConfig::agent();
    module_config.proxy = Some(lll_agent_loop::network::ProxyRoute::Proxy {
        url: proxy.base_url(),
        username: None,
        password: None,
    });
    let network = client(&[("model", module_config)], true);
    let module = network.agent_module("model").unwrap();
    let request = NetworkRequest::new(Method::POST, "http://upstream.invalid/v1/chat")
        .unwrap()
        .json(&serde_json::json!({"stream": true}))
        .unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let recorder = seen.clone();
    let response =
        module.execute_streaming(request, &CancellationToken::default(), &mut move |chunk| {
            recorder.lock().unwrap().extend_from_slice(chunk);
            Ok(())
        });
    // The destination host is not trusted for plaintext HTTP, so strict mode must
    // refuse before any connection happens.
    let error = response.expect_err("untrusted plaintext destination");
    assert_eq!(error.kind, NetworkErrorKind::Forbidden);
    assert_eq!(proxy.hits(), 0);
    assert!(seen.lock().unwrap().is_empty());
}

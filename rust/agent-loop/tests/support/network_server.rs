//! Minimal, bounded mock HTTP/1.1 server for the network integration tests.
//!
//! Deliberately std-only: these tests must never touch a real network, and the cases
//! that matter here (dropped connections, chunked bodies without `Content-Length`,
//! dishonest framing, absolute-form request targets sent to a proxy) are exactly the
//! ones a convenience framework hides. A raw `TcpListener` keeps every byte observable.
//!
//! Lifecycle contract:
//!
//! * one request is served per connection, then the socket is closed, so a client that
//!   retries always opens a fresh connection and hit counts stay unambiguous;
//! * the accept loop polls a stop flag every [`ACCEPT_POLL`], so [`MockServer::drop`]
//!   joins the thread within one poll interval - also when the test panicked, because
//!   unwinding runs destructors;
//! * reads and writes carry short socket timeouts, so a silent or stalled peer cannot
//!   park the serving thread forever.

#![allow(dead_code)]

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Upper bound for one request head; anything larger is treated as a protocol error.
const MAX_HEAD_BYTES: usize = 64 * 1024;
/// Upper bound for a request body the mock is willing to buffer.
const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Accept-loop poll interval; also the worst-case `Drop` delay.
const ACCEPT_POLL: Duration = Duration::from_millis(20);
/// Per-connection socket timeout for reads and writes.
const SOCKET_TIMEOUT: Duration = Duration::from_millis(1_000);

/// One request as the server saw it on the wire.
#[derive(Clone, Debug, Default)]
pub struct RecordedRequest {
    /// Request method, as sent (`GET`, `POST`, ...).
    pub method: String,
    /// Request target. For a proxied plaintext request this is the absolute form
    /// (`http://host:port/path`); for a direct request it is the origin form (`/path`).
    pub target: String,
    /// Header names lower-cased, values trimmed, duplicates preserved in order.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl RecordedRequest {
    /// First value for `name` (matched case-insensitively against the lower-cased key).
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }

    /// All values for `name`, in wire order.
    pub fn header_all(&self, name: &str) -> Vec<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .filter(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
            .collect()
    }

    /// Whether the client used absolute-form, i.e. treated this server as a proxy.
    pub fn is_absolute_form(&self) -> bool {
        self.target.starts_with("http://") || self.target.starts_with("https://")
    }

    /// Origin-form target: strips `scheme://authority` from an absolute-form target.
    pub fn origin_target(&self) -> &str {
        if !self.is_absolute_form() {
            return self.target.as_str();
        }
        let after_scheme = self.target.find("://").map_or(0, |index| index + 3);
        match self.target[after_scheme..].find('/') {
            Some(index) => &self.target[after_scheme + index..],
            None => "/",
        }
    }

    /// Body decoded as UTF-8, for assertions on textual payloads.
    pub fn body_text(&self) -> &str {
        std::str::from_utf8(&self.body).unwrap_or("<non-utf8>")
    }
}

/// What the mock should answer for one request.
#[derive(Clone, Debug)]
pub enum Reply {
    /// A well-formed response. `Content-Length` is added unless the caller supplied one,
    /// which lets a test declare a dishonest length; `Connection: close` is added unless
    /// overridden.
    Respond {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// Exact bytes on the wire, for framing the `Respond` path cannot express.
    Raw(Vec<u8>),
    /// Write a prefix immediately and wait for the test to release the suffix.
    Gated {
        prefix: Vec<u8>,
        suffix: Vec<u8>,
        release: Arc<Mutex<Receiver<()>>>,
    },
    /// Close without answering at all (client sees a dropped connection).
    Close,
}

impl Reply {
    pub fn status(status: u16) -> Self {
        Reply::text(status, "")
    }

    pub fn text(status: u16, body: &str) -> Self {
        Reply::bytes(status, body.as_bytes())
    }

    pub fn bytes(status: u16, body: &[u8]) -> Self {
        Reply::Respond {
            status,
            headers: Vec::new(),
            body: body.to_vec(),
        }
    }

    pub fn gated(prefix: &[u8], suffix: &[u8], release: Arc<Mutex<Receiver<()>>>) -> Self {
        Self::Gated {
            prefix: prefix.to_vec(),
            suffix: suffix.to_vec(),
            release,
        }
    }

    /// Response with an explicit header list; `Content-Length` and `Connection` are still
    /// filled in when absent.
    pub fn with_headers(status: u16, headers: &[(&str, &str)], body: &[u8]) -> Self {
        Reply::Respond {
            status,
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                .collect(),
            body: body.to_vec(),
        }
    }

    /// `Location` redirect with an empty body.
    pub fn redirect(status: u16, location: &str) -> Self {
        Reply::with_headers(status, &[("location", location)], b"")
    }

    /// Chunked response with no `Content-Length`, so the client must stream it.
    pub fn chunked(status: u16, chunks: &[&[u8]]) -> Self {
        let mut out = Vec::new();
        out.extend_from_slice(format!("HTTP/1.1 {status} {}\r\n", reason(status)).as_bytes());
        out.extend_from_slice(b"transfer-encoding: chunked\r\nconnection: close\r\n\r\n");
        for chunk in chunks {
            out.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            out.extend_from_slice(chunk);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"0\r\n\r\n");
        Reply::Raw(out)
    }
}

/// Behaviour for one request: request, zero-based hit index -> reply.
pub type Behavior = dyn Fn(&RecordedRequest, usize) -> Reply + Send + Sync + 'static;

/// Single-use mock server bound to `127.0.0.1` on an ephemeral port.
pub struct MockServer {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MockServer {
    /// Bind on an ephemeral loopback port and start serving with `behavior`.
    pub fn spawn<F>(behavior: F) -> MockServer
    where
        F: Fn(&RecordedRequest, usize) -> Reply + Send + Sync + 'static,
    {
        Self::spawn_bound(("127.0.0.1", 0), behavior).expect("mock server must bind loopback")
    }

    pub fn on_first_upload_chunk<F>(notify: Sender<()>, behavior: F) -> MockServer
    where
        F: Fn(&RecordedRequest, usize) -> Reply + Send + Sync + 'static,
    {
        Self::start(("127.0.0.1", 0), behavior, Some(notify))
            .expect("mock server must bind loopback")
    }

    /// Bind on an explicit address; the caller decides what a bind failure means.
    pub fn spawn_bound<A, F>(address: A, behavior: F) -> io::Result<MockServer>
    where
        A: std::net::ToSocketAddrs,
        F: Fn(&RecordedRequest, usize) -> Reply + Send + Sync + 'static,
    {
        Self::start(address, behavior, None)
    }

    fn start<A, F>(
        address: A,
        behavior: F,
        first_chunk: Option<Sender<()>>,
    ) -> io::Result<MockServer>
    where
        A: std::net::ToSocketAddrs,
        F: Fn(&RecordedRequest, usize) -> Reply + Send + Sync + 'static,
    {
        let listener = TcpListener::bind(address)?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let behavior: Arc<Behavior> = Arc::new(behavior);
        let hits = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            behavior: Arc::clone(&behavior),
            hits: Arc::clone(&hits),
            requests: Arc::clone(&requests),
            stop: Arc::clone(&stop),
            first_chunk,
        };
        let thread = thread::Builder::new()
            .name("mock-http".to_string())
            .spawn(move || accept_loop(listener, &worker))?;
        Ok(MockServer {
            addr,
            hits,
            requests,
            stop,
            thread: Some(thread),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://127.0.0.1:<port>` - a valid proxy URL as well as a base URL.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Absolute URL for `path`; `path` must start with `/` (or be empty).
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    /// Connections accepted so far (counted before the request is parsed).
    pub fn hits(&self) -> usize {
        self.hits.load(Ordering::Acquire)
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Block until `want` connections were accepted or `timeout` elapses; returns the
    /// observed count so the caller can assert on it with a useful message.
    pub fn wait_for_hits(&self, want: usize, timeout: Duration) -> usize {
        let deadline = Instant::now() + timeout;
        loop {
            let hits = self.hits();
            if hits >= want || Instant::now() >= deadline {
                return hits;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Sleep `wait`, then report the connection count. Used to prove that *no* further
    /// connection arrived after an operation that should not have sent anything.
    pub fn quiet(&self, wait: Duration) -> usize {
        thread::sleep(wait);
        self.hits()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        // Signal, then join: a panicking test still unwinds through here, so the thread
        // cannot outlive the process's test harness and nothing keeps accepting.
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Loopback address that nothing listens on, for "the proxy is down" cases.
///
/// The port is claimed and released; the window before reuse is irrelevant because the
/// tests that use it only require a refused connection.
pub fn closed_addr() -> SocketAddr {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("probe bind must succeed");
    let addr = listener.local_addr().expect("probe address");
    drop(listener);
    addr
}

/// Everything the serving thread needs, so the closure captures one value.
struct Worker {
    behavior: Arc<Behavior>,
    hits: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    stop: Arc<AtomicBool>,
    first_chunk: Option<Sender<()>>,
}

fn accept_loop(listener: TcpListener, worker: &Worker) {
    while !worker.stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                let index = worker.hits.fetch_add(1, Ordering::AcqRel);
                serve(stream, worker, index);
            }
            Err(ref error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL);
            }
            // Interrupted or a transient accept failure: keep serving until stopped.
            Err(ref error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

fn serve(stream: TcpStream, worker: &Worker, index: usize) {
    let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));
    let _ = stream.set_nodelay(true);
    let mut stream = stream;
    let request = match read_request(&mut stream, worker.first_chunk.as_ref()) {
        Ok(Some(request)) => request,
        _ => {
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
    };
    let reply = {
        let behavior = worker.behavior.as_ref();
        behavior(&request, index)
    };
    // Record before answering so a test that observes a hit never sees a request whose
    // reply is still in flight as "arrived but unrecorded".
    worker
        .requests
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(request.clone());
    match reply {
        Reply::Respond {
            status,
            headers,
            body,
        } => {
            let mut out = Vec::new();
            out.extend_from_slice(format!("HTTP/1.1 {status} {}\r\n", reason(status)).as_bytes());
            let mut has_length = false;
            let mut has_connection = false;
            for (name, value) in &headers {
                if name.eq_ignore_ascii_case("content-length") {
                    has_length = true;
                }
                if name.eq_ignore_ascii_case("connection") {
                    has_connection = true;
                }
                out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
            }
            if !has_length {
                out.extend_from_slice(format!("content-length: {}\r\n", body.len()).as_bytes());
            }
            if !has_connection {
                out.extend_from_slice(b"connection: close\r\n");
            }
            out.extend_from_slice(b"\r\n");
            out.extend_from_slice(&body);
            let _ = stream.write_all(&out);
            let _ = stream.flush();
        }
        Reply::Raw(bytes) => {
            let _ = stream.write_all(&bytes);
            let _ = stream.flush();
        }
        Reply::Gated {
            prefix,
            suffix,
            release,
        } => {
            if stream.write_all(&prefix).is_ok()
                && release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .is_ok()
            {
                let _ = stream.write_all(&suffix);
            }
        }
        Reply::Close => {}
    }
    // Half-close first so the peer sees a clean end of body even when it stops reading.
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.shutdown(Shutdown::Both);
}

fn read_request(
    stream: &mut TcpStream,
    first_chunk: Option<&Sender<()>>,
) -> io::Result<Option<RecordedRequest>> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 2048];
    let head_end = loop {
        if let Some(position) = find_subsequence(&buffer, b"\r\n\r\n") {
            break position;
        }
        if buffer.len() > MAX_HEAD_BYTES {
            return Ok(None);
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(None),
            Ok(count) => buffer.extend_from_slice(&chunk[..count]),
            // A timeout or reset before a full head is not a request we can answer.
            Err(_) => return Ok(None),
        }
    };

    let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or_default().trim().to_string();
    let target = parts.next().unwrap_or_default().trim().to_string();
    if method.is_empty() || target.is_empty() {
        return Ok(None);
    }

    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }

    let content_length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    let incoming = (&buffer[head_end + 4..]).chain(stream);
    let body = if headers
        .iter()
        .any(|(name, value)| name == "transfer-encoding" && value.eq_ignore_ascii_case("chunked"))
    {
        read_chunked(&mut BufReader::new(incoming), first_chunk)?
    } else {
        if content_length > MAX_BODY_BYTES {
            return Ok(None);
        }
        let mut body = Vec::new();
        incoming
            .take(content_length as u64)
            .read_to_end(&mut body)?;
        body
    };

    Ok(Some(RecordedRequest {
        method,
        target,
        headers,
        body,
    }))
}

fn read_chunked(
    reader: &mut impl BufRead,
    first_chunk: Option<&Sender<()>>,
) -> io::Result<Vec<u8>> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid mock chunked body");
    let mut body = Vec::new();
    loop {
        let mut line = String::new();
        Read::take(&mut *reader, 128).read_line(&mut line)?;
        let size = line.strip_suffix("\r\n").ok_or_else(invalid)?;
        let size = usize::from_str_radix(size, 16).map_err(|_| invalid())?;
        if size > MAX_BODY_BYTES - body.len() {
            return Err(invalid());
        }
        let offset = body.len();
        body.resize(offset + size, 0);
        reader.read_exact(&mut body[offset..])?;
        let mut delimiter = [0; 2];
        reader.read_exact(&mut delimiter)?;
        if &delimiter != b"\r\n" {
            return Err(invalid());
        }
        if size == 0 {
            return Ok(body);
        }
        if offset == 0 {
            if let Some(notify) = first_chunk {
                let _ = notify.send(());
            }
        }
    }
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        407 => "Proxy Authentication Required",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Status",
    }
}

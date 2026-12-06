//! Test-only TLS plumbing for the network integration tests.
//!
//! Two things live here:
//!
//! * certificate material generated at runtime, never written to disk and never
//!   printed, so the tests carry no fixture keys and cannot accidentally ship one;
//! * a bounded loopback TLS server that answers a fixed HTTP response.
//!
//! The server is deterministic on purpose: it accepts a fixed, small number of
//! connections, records what happened to each one (a client that *rejects* our
//! certificate is an expected outcome, not a panic), polls for its stop flag so
//! dropping it always joins, and pins the `ring` crypto provider explicitly. The
//! last point matters: calling `rustls::crypto::ring::install_default()` would race
//! with reqwest's own provider selection in a parallel test binary, so this module
//! never installs a process-wide default.

#![allow(dead_code)]

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rcgen::{
    date_time_ymd, BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::version::{TLS12, TLS13};
use rustls::{ServerConfig, ServerConnection, StreamOwned};

/// Fixed response body. Short and exact so assertions do not need substring checks.
pub const BODY: &str = "tls-ok";

/// Hard ceiling on accepted connections per server, so a misbehaving client cannot
/// keep a test server alive after a test gave up on it.
const MAX_CONNECTIONS: usize = 6;
/// Every wait in this module is bounded: socket I/O by these timeouts, and waiting
/// for a recorded outcome by the caller's explicit timeout.
const SOCKET_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_POLL: Duration = Duration::from_millis(2);
/// Cap on the HTTP request head buffered before answering, so a client that never
/// finishes its request cannot grow this server's memory.
const MAX_REQUEST_BYTES: usize = 16 * 1024;

/// Validity window for a generated certificate.
///
/// The two skewed variants are wrong in *some* direction relative to any plausible
/// runner clock (the module is built and run in the present decade), so a rejected
/// handshake stays rejected whatever the machine thinks "now" is.
#[derive(Clone, Copy)]
pub enum ValidFor {
    /// `rcgen`'s default window, wide enough that the current clock is irrelevant.
    Current,
    /// Entirely in the past.
    Expired,
    /// Entirely in the future.
    NotYetValid,
}

/// A runtime-generated certificate plus the private key that belongs to it.
///
/// The key never leaves this process and is never formatted into an assertion
/// message: `Debug` is deliberately not derived.
pub struct TestCert {
    cert: Certificate,
    key: KeyPair,
}

impl TestCert {
    /// Self-signed certificate for the given subject alternative names.
    ///
    /// Names are handed to `rcgen` verbatim, which encodes an IP literal as an IP
    /// SAN and anything else as a DNS SAN. Tests rely on that distinction: a
    /// certificate naming `127.0.0.1` must not satisfy a request for `localhost`.
    pub fn self_signed(names: &[&str], valid_for: ValidFor) -> Self {
        let key = KeyPair::generate().expect("generate leaf key pair");
        let cert = certificate_params(names, valid_for)
            .self_signed(&key)
            .expect("self-sign leaf certificate");
        Self { cert, key }
    }

    /// Self-signed certificate authority used to issue one leaf.
    ///
    /// `CA:TRUE` is set here and only here: a leaf issued by this authority stays
    /// `CA:FALSE`, because rustls refuses to use a CA certificate as an end entity.
    pub fn authority() -> Self {
        let key = KeyPair::generate().expect("generate authority key pair");
        let mut params = CertificateParams::new(Vec::new()).expect("empty SAN list");
        let mut distinguished_name = DistinguishedName::new();
        distinguished_name.push(DnType::CommonName, "lll-agent-loop test authority");
        params.distinguished_name = distinguished_name;
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        let cert = params
            .self_signed(&key)
            .expect("self-sign authority certificate");
        Self { cert, key }
    }

    /// Leaf certificate for `names`, signed by `authority`.
    pub fn leaf(authority: &TestCert, names: &[&str]) -> Self {
        let key = KeyPair::generate().expect("generate leaf key pair");
        let cert = certificate_params(names, ValidFor::Current)
            .signed_by(&key, &authority.cert, &authority.key)
            .expect("issue leaf certificate");
        Self { cert, key }
    }

    /// PEM encoding, as a config file would carry it.
    pub fn pem(&self) -> String {
        self.cert.pem()
    }

    /// DER encoding, as a binary config blob would carry it.
    pub fn der(&self) -> Vec<u8> {
        self.cert.der().to_vec()
    }

    fn chain_der(&self) -> CertificateDer<'static> {
        self.cert.der().clone()
    }

    fn key_der(&self) -> PrivateKeyDer<'static> {
        // `rcgen` serialises an ECDSA key pair as a PKCS#8 document.
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.serialize_der()))
    }
}

/// Build the common parameter block so every generated certificate is shaped the
/// same way except for the fields a test deliberately varies.
fn certificate_params(names: &[&str], valid_for: ValidFor) -> CertificateParams {
    let names: Vec<String> = names.iter().map(|name| (*name).to_string()).collect();
    let mut params = CertificateParams::new(names).expect("subject alternative names");
    let mut distinguished_name = DistinguishedName::new();
    distinguished_name.push(DnType::CommonName, "lll-agent-loop test certificate");
    params.distinguished_name = distinguished_name;
    // Literal `CA:FALSE`. Importing a self-signed certificate as a trust anchor must
    // not silently turn it into an authority, and rustls must still accept the same
    // certificate as the end entity a server presents.
    params.is_ca = IsCa::ExplicitNoCa;
    // `rcgen` leaves EKU empty by default. rustls accepts an absent EKU extension but
    // requires `serverAuth` as soon as one is present, so state the intent instead of
    // relying on the default.
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    match valid_for {
        ValidFor::Current => {}
        ValidFor::Expired => {
            params.not_before = date_time_ymd(2020, 1, 1);
            params.not_after = date_time_ymd(2021, 1, 1);
        }
        ValidFor::NotYetValid => {
            params.not_before = date_time_ymd(2099, 1, 1);
            params.not_after = date_time_ymd(2100, 1, 1);
        }
    }
    params
}

/// The chain a test server presents: leaf first, issuer afterwards.
pub struct ServerIdentity {
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

impl ServerIdentity {
    /// Present exactly one self-signed certificate.
    pub fn single(cert: &TestCert) -> Self {
        Self {
            chain: vec![cert.chain_der()],
            key: cert.key_der(),
        }
    }

    /// Present a leaf followed by the authority that issued it, which is what a real
    /// deployment often sends even though sending the root is optional.
    pub fn with_issuer(leaf: &TestCert, issuer: &TestCert) -> Self {
        Self {
            chain: vec![leaf.chain_der(), issuer.chain_der()],
            key: leaf.key_der(),
        }
    }
}

/// What happened to one accepted TCP connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    /// The handshake finished and one HTTP request was answered.
    Served,
    /// The peer aborted before a request arrived, typically because it refused the
    /// certificate. Expected outcome for every negative test.
    Rejected,
    /// The handshake finished but the request or response was cut short.
    Incomplete,
}

/// Loopback TLS server: one fixed response, a bounded number of connections, and a
/// stop flag that `Drop` sets before joining the worker thread.
pub struct TestTlsServer {
    port: u16,
    stop: Arc<AtomicBool>,
    accepted: Arc<AtomicUsize>,
    observed: Arc<Mutex<Vec<Connection>>>,
    worker: Option<JoinHandle<()>>,
}

impl TestTlsServer {
    /// Bind an ephemeral loopback port and start serving in the background.
    pub fn start(identity: ServerIdentity) -> Self {
        let bind_addr = (Ipv4Addr::LOCALHOST, 0);
        let listener = TcpListener::bind(bind_addr).expect("bind loopback TLS server");
        listener
            .set_nonblocking(true)
            .expect("non-blocking loopback listener");
        let port = listener
            .local_addr()
            .expect("loopback listener address")
            .port();
        let config = server_config(identity);
        let stop = Arc::new(AtomicBool::new(false));
        let accepted = Arc::new(AtomicUsize::new(0));
        let observed = Arc::new(Mutex::new(Vec::new()));
        let worker = {
            let stop = Arc::clone(&stop);
            let accepted = Arc::clone(&accepted);
            let observed = Arc::clone(&observed);
            thread::spawn(move || {
                while !stop.load(Ordering::Acquire)
                    && accepted.load(Ordering::Acquire) < MAX_CONNECTIONS
                {
                    match listener.accept() {
                        Ok((socket, _)) => {
                            // Counted before the handshake starts, so the value is
                            // visible even when the peer rejects our certificate.
                            accepted.fetch_add(1, Ordering::Release);
                            let outcome = serve(socket, &config);
                            if let Ok(mut observed) = observed.lock() {
                                observed.push(outcome);
                            }
                        }
                        Err(error) if error.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(ACCEPT_POLL);
                        }
                        // A peer that vanished between SYN and accept must not stop
                        // the listener; there are more connections to record.
                        Err(_) => thread::sleep(ACCEPT_POLL),
                    }
                }
            })
        };
        Self {
            port,
            stop,
            accepted,
            observed,
            worker: Some(worker),
        }
    }

    /// `https://` base URL for a host the presented certificate names.
    pub fn url(&self, host: &str) -> String {
        format!("https://{host}:{}/", self.port)
    }

    /// TCP connections accepted so far.
    ///
    /// Incremented before the handshake, so reading it right after a request proves
    /// how many sockets the client opened: a retried or reconnected attempt would
    /// already be visible here.
    pub fn accepted(&self) -> usize {
        self.accepted.load(Ordering::Acquire)
    }

    /// Snapshot of the recorded outcomes, without waiting.
    pub fn outcomes(&self) -> Vec<Connection> {
        self.observed
            .lock()
            .expect("outcome list is not poisoned")
            .clone()
    }

    /// Wait until `count` connections have been fully handled, then return the
    /// recorded outcomes.
    ///
    /// Each connection is recorded *after* the client already has its response, so
    /// the assertions need a bounded wait rather than an outright snapshot. The wait
    /// never exceeds `timeout` and returns the partial list on timeout, which makes
    /// a failure message point at what actually happened.
    pub fn wait_for(&self, count: usize, timeout: Duration) -> Vec<Connection> {
        let deadline = Instant::now() + timeout;
        loop {
            let snapshot = self.outcomes();
            if snapshot.len() >= count || Instant::now() >= deadline {
                return snapshot;
            }
            thread::sleep(ACCEPT_POLL);
        }
    }
}

impl Drop for TestTlsServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            // A failed join only means the worker panicked; the assertions on
            // recorded outcomes already surface that with a readable message.
            let _ = worker.join();
        }
    }
}

/// Pin the crypto provider instead of installing a process default.
fn server_config(identity: ServerIdentity) -> Arc<ServerConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13, &TLS12])
        .expect("ring provider supports TLS 1.2 and 1.3")
        .with_no_client_auth()
        .with_single_cert(identity.chain, identity.key)
        .expect("presented certificate chain and key must match");
    Arc::new(config)
}

/// Serve one connection: bounded TLS handshake, one bounded request, one response.
fn serve(socket: TcpStream, config: &Arc<ServerConfig>) -> Connection {
    // macOS can let an accepted socket inherit the listener's non-blocking flag.
    // `read_request` would then see `WouldBlock` before the ClientHello arrives and
    // record a rejection even though the client is healthy. Timeouts below only
    // bound a blocking socket, so restore blocking mode first.
    if socket.set_nonblocking(false).is_err() {
        return Connection::Rejected;
    }
    // Errors here only mean the default blocking behaviour stays; the socket is
    // still bounded by the request deadline the client applies.
    let _ = socket.set_read_timeout(Some(SOCKET_TIMEOUT));
    let _ = socket.set_write_timeout(Some(SOCKET_TIMEOUT));
    let _ = socket.set_nodelay(true);

    let Ok(connection) = ServerConnection::new(Arc::clone(config)) else {
        return Connection::Rejected;
    };
    let mut stream = StreamOwned::new(connection, socket);
    if !read_request(&mut stream) {
        return Connection::Rejected;
    }

    let response = format!(
        "HTTP/1.1 200 OK\r\n\
         content-type: text/plain\r\n\
         content-length: {}\r\n\
         connection: close\r\n\
         \r\n\
         {BODY}",
        BODY.len()
    );
    // Written through the connection's writer rather than `Stream::write`, because
    // the convenience impl may attempt a blocking read to make progress, and this
    // server only ever speaks after the request has fully arrived.
    {
        let mut writer = stream.conn.writer();
        if writer.write_all(response.as_bytes()).is_err() {
            return Connection::Incomplete;
        }
    }
    while stream.conn.wants_write() {
        if stream.conn.write_tls(&mut stream.sock).is_err() {
            return Connection::Incomplete;
        }
    }
    // A clean TLS shutdown keeps the client from reporting a truncated response.
    stream.conn.send_close_notify();
    while stream.conn.wants_write() {
        if stream.conn.write_tls(&mut stream.sock).is_err() {
            break;
        }
    }
    let _ = stream.sock.flush();
    let _ = stream.sock.shutdown(Shutdown::Write);
    Connection::Served
}

/// Read until the HTTP request head is complete.
///
/// Returns `false` for a refused handshake, an early close, or a request that never
/// completes: all expected shapes in the negative tests.
fn read_request(stream: &mut StreamOwned<ServerConnection, TcpStream>) -> bool {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 1024];
    while request.len() <= MAX_REQUEST_BYTES {
        match stream.read(&mut buffer) {
            Ok(0) => return false,
            Ok(count) => {
                request.extend_from_slice(&buffer[..count]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    return true;
                }
            }
            // A peer that refuses our certificate answers with an alert, which
            // surfaces here as an I/O error. That is a recorded rejection, not a
            // failure of this server.
            Err(_) => return false,
        }
    }
    false
}

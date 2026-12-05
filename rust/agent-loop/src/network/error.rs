use std::error::Error;
use std::fmt;

/// Stable classifications. Security, certificate, and configuration failures are
/// deliberately absent from the configurable list of retryable errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkErrorKind {
    InvalidConfiguration,
    InvalidRequest,
    UnknownModule,
    Forbidden,
    Certificate,
    Proxy,
    ProxyRejected,
    Connect,
    Timeout,
    Connection,
    ResponseBody,
    ResponseTooLarge,
    Redirect,
    Cancelled,
    DeadlineExceeded,
}

/// A redacted transport error. Never stores reqwest's Display text (which may
/// contain the URL/query), server bodies, credentials, or request headers.
#[derive(Clone, Debug)]
pub struct NetworkError {
    pub kind: NetworkErrorKind,
    /// Number of top-level attempts started, including the initial attempt.
    pub attempts: usize,
    message: String,
    pub(crate) request_not_sent: bool,
    /// Set once the server had begun responding (headers read or a chunk
    /// delivered). Read-only to callers so a partial stream is never replayed.
    pub(crate) response_started: bool,
}

impl NetworkError {
    pub fn new(kind: NetworkErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            attempts: 0,
            message: message.into(),
            request_not_sent: false,
            response_started: false,
        }
    }

    /// Whether the request was provably never put on the wire before failing.
    ///
    /// This is the conservative signal a router uses for cross-provider failover:
    /// only a request that never reached the server may be retried on another
    /// provider. The field is private and can only be set by the transport, so a
    /// caller cannot forge failover evidence.
    pub fn request_was_not_sent(&self) -> bool {
        self.request_not_sent
    }

    /// Whether the server had already begun responding when this error occurred.
    ///
    /// A truncated or aborted stream sets this, and such a response must never be
    /// retried: bytes the caller already consumed cannot be un-delivered.
    pub fn response_started(&self) -> bool {
        self.response_started
    }

    pub(crate) fn with_attempts(mut self, attempts: usize) -> Self {
        self.attempts = attempts;
        self
    }

    pub(crate) fn before_send(mut self) -> Self {
        self.request_not_sent = true;
        self
    }

    pub(crate) fn started_response(mut self) -> Self {
        self.response_started = true;
        self
    }
}

impl fmt::Display for NetworkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for NetworkError {}

/// Bound on how many chain links are inspected in total, so that a `source()` /
/// `get_ref()` implementation that cycles cannot stall error classification and
/// a doubly linked chain cannot be walked exponentially often.
const MAX_CAUSE_STEPS: usize = 128;

/// Typed evidence collected from an error chain.
///
/// Only concrete error types are inspected: `Display` text is never used for
/// classification because it may carry URLs, headers, or certificate detail.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CauseEvidence {
    /// A typed `rustls::Error` was found anywhere in the chain.
    tls: bool,
    /// Some `io::Error` reports `InvalidData`, which is how `rustls` hands a
    /// handshake or certificate failure to `std::io`.
    invalid_data: bool,
    /// Some `io::Error` reports a transient connection kind.
    transient: bool,
    /// A timeout was reported by `reqwest` or by a nested `io::Error`.
    timeout: bool,
}

/// Walk an error chain by concrete type, collecting [`CauseEvidence`].
///
/// Traversal follows both `Error::source` and `io::Error::get_ref`, because
/// `source()` can skip the payload an `io::Error` was built from: a TLS failure
/// arriving as `io::Error::Other(io::Error::InvalidData(rustls::Error))` is
/// invisible to a level-by-level `source()` walk plus one `get_ref` peek.
/// The shared step budget is [`MAX_CAUSE_STEPS`].
fn scan_causes(cause: &(dyn Error + 'static), budget: &mut usize, out: &mut CauseEvidence) {
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    if cause.is::<rustls::Error>() {
        out.tls = true;
    }
    if cause
        .downcast_ref::<reqwest::Error>()
        .is_some_and(reqwest::Error::is_timeout)
    {
        out.timeout = true;
    }
    if let Some(io) = cause.downcast_ref::<std::io::Error>() {
        match io.kind() {
            std::io::ErrorKind::InvalidData => out.invalid_data = true,
            std::io::ErrorKind::TimedOut => out.timeout = true,
            std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::NotConnected
            | std::io::ErrorKind::UnexpectedEof => out.transient = true,
            _ => {}
        }
        // The boxed payload is where `rustls` keeps the typed error.
        if let Some(inner) = io.get_ref() {
            scan_causes(inner, budget, out);
        }
    }
    if let Some(next) = cause.source() {
        scan_causes(next, budget, out);
    }
}

/// Inspect everything reachable from `cause` within the step budget.
fn cause_evidence(cause: &(dyn Error + 'static)) -> CauseEvidence {
    let mut evidence = CauseEvidence::default();
    let mut budget = MAX_CAUSE_STEPS;
    scan_causes(cause, &mut budget, &mut evidence);
    evidence
}

pub(crate) fn transport_error(error: &reqwest::Error, via_proxy: bool) -> NetworkError {
    // A TLS failure is often also is_connect(), so typed causes are inspected
    // first: reporting one as Connect would make a fatal certificate failure
    // look retryable.
    let evidence = cause_evidence(error);
    if evidence.tls || (error.is_connect() && evidence.invalid_data) {
        return NetworkError::new(
            NetworkErrorKind::Certificate,
            "TLS handshake or certificate verification failed",
        );
    }
    if error.is_builder() {
        NetworkError::new(NetworkErrorKind::InvalidRequest, "invalid HTTP request")
    } else if error.is_timeout() {
        let timeout = NetworkError::new(NetworkErrorKind::Timeout, "network operation timed out");
        if error.is_connect() {
            timeout.before_send()
        } else {
            timeout
        }
    } else if error.is_connect() && via_proxy && !evidence.transient {
        // reqwest does not expose CONNECT/SOCKS authentication status as a typed
        // public error. Unknown proxy handshake rejections fail closed rather
        // than accidentally treating a 407/authentication failure as transient.
        NetworkError::new(NetworkErrorKind::ProxyRejected, "proxy handshake rejected")
    } else if error.is_connect() {
        let kind = if via_proxy {
            NetworkErrorKind::Proxy
        } else {
            NetworkErrorKind::Connect
        };
        NetworkError::new(kind, "network connection failed").before_send()
    } else if error.is_body() || error.is_decode() {
        NetworkError::new(
            NetworkErrorKind::ResponseBody,
            "response body could not be read",
        )
    } else {
        NetworkError::new(NetworkErrorKind::Connection, "HTTP transport failed")
    }
}

pub(crate) fn body_error(error: &std::io::Error) -> NetworkError {
    let evidence = cause_evidence(error);
    if evidence.timeout {
        return NetworkError::new(NetworkErrorKind::Timeout, "response body timed out");
    }
    NetworkError::new(
        NetworkErrorKind::ResponseBody,
        "response body could not be read",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A certificate failure shaped like the real one: a typed `rustls::Error`
    /// inside `io::Error::InvalidData` (rustls' own conversion), wrapped again by
    /// `io::Error::Other` layers as hyper/tower add them.
    fn nested_rustls_error() -> std::io::Error {
        std::io::Error::other(std::io::Error::other(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer),
        )))
    }

    #[test]
    fn nested_rustls_error_is_found_by_shared_traversal() {
        let error = nested_rustls_error();

        // One level of inspection cannot see it: the top link is an io::Error and
        // its immediate payload is only another io::Error.
        assert!(!(&error as &dyn Error).is::<rustls::Error>());
        let payload = error.get_ref().expect("io payload");
        assert!(payload.is::<std::io::Error>());
        assert!(!payload.is::<rustls::Error>());

        let evidence = cause_evidence(&error);
        assert!(evidence.tls, "nested rustls error must be detected");
        assert!(evidence.invalid_data);
        assert!(!evidence.timeout);
    }

    #[test]
    fn nested_timeout_is_still_detected() {
        let timeout = std::io::Error::other(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "response body timed out",
        ));
        assert_eq!(body_error(&timeout).kind, NetworkErrorKind::Timeout);

        let truncated = std::io::Error::other(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "body truncated",
        ));
        let evidence = cause_evidence(&truncated);
        assert!(evidence.transient);
        assert!(!evidence.timeout);
        assert_eq!(body_error(&truncated).kind, NetworkErrorKind::ResponseBody);
    }

    #[test]
    fn traversal_terminates_on_deep_chains() {
        let mut error = std::io::Error::other("leaf");
        for _ in 0..(MAX_CAUSE_STEPS * 2) {
            error = std::io::Error::other(error);
        }
        let evidence = cause_evidence(&error);
        assert!(!evidence.tls);
        assert_eq!(body_error(&error).kind, NetworkErrorKind::ResponseBody);
    }
}

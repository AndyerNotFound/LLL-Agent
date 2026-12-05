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
}

impl NetworkError {
    pub fn new(kind: NetworkErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            attempts: 0,
            message: message.into(),
            request_not_sent: false,
        }
    }

    pub(crate) fn with_attempts(mut self, attempts: usize) -> Self {
        self.attempts = attempts;
        self
    }

    pub(crate) fn before_send(mut self) -> Self {
        self.request_not_sent = true;
        self
    }
}

impl fmt::Display for NetworkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for NetworkError {}

pub(crate) fn transport_error(error: &reqwest::Error, via_proxy: bool) -> NetworkError {
    // A TLS failure is often also is_connect(). Inspect wrapped io errors too:
    // io::Error::source can skip the immediately wrapped error on some versions.
    let mut source: Option<&(dyn Error + 'static)> = Some(error);
    let mut transient_io = false;
    while let Some(cause) = source {
        let io = cause.downcast_ref::<std::io::Error>();
        if cause.is::<rustls::Error>()
            || io.and_then(std::io::Error::get_ref).is_some_and(|inner| inner.is::<rustls::Error>())
            || error.is_connect() && io.is_some_and(|io| io.kind() == std::io::ErrorKind::InvalidData)
        {
            return NetworkError::new(NetworkErrorKind::Certificate, "TLS handshake or certificate verification failed");
        }
        if let Some(io) = io {
            transient_io |= matches!(io.kind(), std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::NotConnected | std::io::ErrorKind::TimedOut
                | std::io::ErrorKind::UnexpectedEof);
        }
        source = cause.source();
    }
    if error.is_builder() {
        NetworkError::new(NetworkErrorKind::InvalidRequest, "invalid HTTP request")
    } else if error.is_timeout() {
        let timeout = NetworkError::new(NetworkErrorKind::Timeout, "network operation timed out");
        if error.is_connect() { timeout.before_send() } else { timeout }
    } else if error.is_connect() && via_proxy && !transient_io {
        // reqwest does not expose CONNECT/SOCKS authentication status as a typed
        // public error. Unknown proxy handshake rejections fail closed rather
        // than accidentally treating a 407/authentication failure as transient.
        NetworkError::new(NetworkErrorKind::ProxyRejected, "proxy handshake rejected")
    } else if error.is_connect() {
        let kind = if via_proxy { NetworkErrorKind::Proxy } else { NetworkErrorKind::Connect };
        NetworkError::new(kind, "network connection failed").before_send()
    } else if error.is_body() || error.is_decode() {
        NetworkError::new(NetworkErrorKind::ResponseBody, "response body could not be read")
    } else {
        NetworkError::new(NetworkErrorKind::Connection, "HTTP transport failed")
    }
}

pub(crate) fn body_error(error: &std::io::Error) -> NetworkError {
    let mut source: Option<&(dyn Error + 'static)> = Some(error);
    while let Some(cause) = source {
        if cause.downcast_ref::<reqwest::Error>().is_some_and(reqwest::Error::is_timeout)
            || cause.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == std::io::ErrorKind::TimedOut)
        {
            return NetworkError::new(NetworkErrorKind::Timeout, "response body timed out");
        }
        source = cause.source();
    }
    NetworkError::new(NetworkErrorKind::ResponseBody, "response body could not be read")
}

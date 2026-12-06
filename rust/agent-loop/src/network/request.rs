use super::upload::Upload;
use super::{NetworkError, NetworkErrorKind};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use reqwest::{Method, StatusCode, Url};
use serde::Serialize;
use std::fmt;
use std::io::Read;
use std::time::Duration;

/// Buffered or streamed HTTP request. Replaying an unsafe method requires
/// explicit server-side idempotency support and a reopenable request body.
#[derive(Clone)]
pub struct NetworkRequest {
    pub method: Method,
    pub url: Url,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    pub(super) upload: Option<Upload>,
    /// May only reduce the configured per-attempt timeout. Overall retry time
    /// remains bounded by RequestLimits::total_timeout_millis and cancellation.
    pub timeout: Option<Duration>,
    pub(crate) idempotency_key: Option<HeaderValue>,
    /// Set only by the host's explicit event-stream entry point.
    pub(crate) event_stream: bool,
}

impl NetworkRequest {
    pub fn new(method: Method, url: &str) -> Result<Self, NetworkError> {
        if url.len() > 16_384 || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(NetworkError::new(
                NetworkErrorKind::InvalidRequest,
                "invalid request URL",
            ));
        }
        let url = Url::parse(url).map_err(|_| {
            NetworkError::new(NetworkErrorKind::InvalidRequest, "invalid request URL")
        })?;
        super::policy::validate_url_shape(&url)?;
        Ok(Self {
            method,
            url,
            headers: HeaderMap::new(),
            body: Vec::new(),
            upload: None,
            timeout: None,
            idempotency_key: None,
            event_stream: false,
        })
    }

    pub fn header(mut self, name: &str, value: &str) -> Result<Self, NetworkError> {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
            NetworkError::new(
                NetworkErrorKind::InvalidRequest,
                "invalid request header name",
            )
        })?;
        let mut value = HeaderValue::from_str(value).map_err(|_| {
            NetworkError::new(
                NetworkErrorKind::InvalidRequest,
                "invalid request header value",
            )
        })?;
        if matches!(
            name.as_str(),
            "authorization" | "cookie" | "x-api-key" | "api-key"
        ) {
            value.set_sensitive(true);
        }
        self.headers.insert(name, value);
        Ok(self)
    }

    pub fn json<T: Serialize + ?Sized>(mut self, body: &T) -> Result<Self, NetworkError> {
        self.upload = None;
        self.body = serde_json::to_vec(body).map_err(|_| {
            NetworkError::new(
                NetworkErrorKind::InvalidRequest,
                "request JSON could not be encoded",
            )
        })?;
        self.headers
            .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        Ok(self)
    }

    /// Serialize JSON as the HTTP client consumes chunks. The owned value is
    /// encoded again if policy authorizes a replay, so its serialization must
    /// be stable across attempts.
    pub fn json_stream<T: Serialize + Send + Sync + 'static>(
        mut self,
        value: T,
    ) -> Result<Self, NetworkError> {
        self.body = Vec::new();
        self.upload = Some(Upload::json(value));
        self.header("content-type", "application/json")
    }

    /// Stream from a reader once across all clones. A blocking user reader
    /// should return promptly or implement its own timeout. Cancelling the
    /// exchange closes the body channel but cannot interrupt arbitrary Read code.
    pub fn stream_body(mut self, reader: impl Read + Send + 'static) -> Self {
        self.body = Vec::new();
        self.upload = Some(Upload::reader(reader));
        self
    }

    pub(super) fn clear_body(&mut self) {
        self.body.clear();
        self.upload = None;
    }

    pub(super) fn can_reopen_body(&self) -> bool {
        self.upload.as_ref().map_or(true, Upload::can_reopen)
    }

    /// Only use when the destination documents server-side deduplication for
    /// this header. A stable key is retained across retries and same-origin hops.
    pub fn with_idempotency_key(mut self, key: &str) -> Result<Self, NetworkError> {
        if key.is_empty() || key.len() > 255 {
            return Err(NetworkError::new(
                NetworkErrorKind::InvalidRequest,
                "invalid idempotency key",
            ));
        }
        let mut value = HeaderValue::from_str(key).map_err(|_| {
            NetworkError::new(NetworkErrorKind::InvalidRequest, "invalid idempotency key")
        })?;
        value.set_sensitive(true);
        self.headers.insert("idempotency-key", value.clone());
        self.idempotency_key = Some(value);
        Ok(self)
    }

    pub(crate) fn replayable(&self) -> bool {
        self.can_reopen_body()
            && (self.is_safe_method()
                || self.idempotency_key.as_ref().is_some_and(|key| {
                    self.headers.get("idempotency-key") == Some(key)
                        && self.headers.get_all("idempotency-key").iter().count() == 1
                }))
    }

    pub(crate) fn is_safe_method(&self) -> bool {
        self.method == Method::GET || self.method == Method::HEAD || self.method == Method::OPTIONS
    }
}

impl fmt::Debug for NetworkRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetworkRequest")
            .field("method", &self.method)
            .field("url", &"<redacted>")
            .field("headers", &"<redacted>")
            .field("body_bytes", &self.body.len())
            .field("streaming_body", &self.upload.is_some())
            .finish()
    }
}

pub struct NetworkResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    /// Initial attempt plus policy retries; redirects do not increment this.
    pub attempts: usize,
    pub redirects: usize,
}

impl NetworkResponse {
    pub fn text(&self) -> Result<&str, NetworkError> {
        std::str::from_utf8(&self.body).map_err(|_| {
            NetworkError::new(NetworkErrorKind::ResponseBody, "response is not UTF-8")
                .with_attempts(self.attempts)
        })
    }
}

impl fmt::Debug for NetworkResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetworkResponse")
            .field("status", &self.status)
            .field("body_bytes", &self.body.len())
            .field("attempts", &self.attempts)
            .field("redirects", &self.redirects)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_replay_requires_explicit_server_idempotency_support() {
        let request = NetworkRequest::new(Method::POST, "https://example.com/").unwrap();
        assert!(!request
            .clone()
            .header("idempotency-key", "present-only")
            .unwrap()
            .replayable());
        let mut opted_in = request.with_idempotency_key("stable").unwrap();
        assert!(opted_in.replayable());
        opted_in.headers.remove("idempotency-key");
        assert!(!opted_in.replayable());
    }

    #[test]
    fn buffered_and_json_uploads_may_reopen_but_readers_are_one_shot() {
        let request = NetworkRequest::new(Method::POST, "https://example.com/")
            .unwrap()
            .with_idempotency_key("supported")
            .unwrap();
        let json = request.clone().json_stream(vec![1, 2]).unwrap();
        assert!(json.replayable());
        assert!(json.body.is_empty());
        let reader = request.stream_body(std::io::Cursor::new(vec![1, 2]));
        assert!(!reader.replayable());
        assert!(!reader.can_reopen_body());
        assert!(reader.json(&vec![1, 2]).unwrap().replayable());
    }

    #[test]
    fn url_and_debug_never_expose_credentials() {
        assert!(NetworkRequest::new(Method::GET, "https://user:pass@example.com").is_err());
        assert!(NetworkRequest::new(Method::GET, "https://example.com/\npath").is_err());
        let request = NetworkRequest::new(Method::GET, "https://example.com/?key=secret")
            .unwrap()
            .header("x-custom-secret", "another-secret")
            .unwrap();
        let debug = format!("{request:?}");
        assert!(!debug.contains("secret"));
        assert!(!debug.contains("example.com"));
    }
}

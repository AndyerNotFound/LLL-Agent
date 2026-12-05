use super::{NetworkError, NetworkErrorKind};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use reqwest::{Method, StatusCode, Url};
use serde::Serialize;
use std::fmt;
use std::time::Duration;

/// Absolute ceiling on a caller-supplied attempt limit. Keeps a single request
/// from claiming an attempt budget that no retry policy can ever reach.
const MAX_ATTEMPT_LIMIT: usize = 101;

/// Header names whose values must never be logged, compared, or replayed to a
/// different origin. Gemini authenticates with `x-goog-api-key`; the
/// transport-owned `proxy-authorization` is listed as defence in depth so a
/// future caller path cannot leak the proxy credential by accident.
const SENSITIVE_REQUEST_HEADERS: &[&str] = &[
    "authorization",
    "cookie",
    "x-api-key",
    "api-key",
    "x-goog-api-key",
    "proxy-authorization",
];

/// Buffered/replayable request. Replaying a non-safe method is opt-in and needs
/// server-side idempotency support, not merely a conveniently named header.
#[derive(Clone)]
pub struct NetworkRequest {
    pub method: Method,
    pub url: Url,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    /// May only reduce the configured per-attempt timeout. Overall retry time
    /// remains bounded by RequestLimits::total_timeout_millis and cancellation.
    pub timeout: Option<Duration>,
    pub(crate) idempotency_key: Option<HeaderValue>,
    /// Caller ceiling on real top-level attempts for this request. `None` defers
    /// entirely to the retry policy; the effective limit is always the smaller of
    /// this value and `max_retries + 1`, and tools stay at one attempt.
    pub(crate) attempt_limit: Option<usize>,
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
            timeout: None,
            idempotency_key: None,
            attempt_limit: None,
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
        if SENSITIVE_REQUEST_HEADERS.contains(&name.as_str()) {
            value.set_sensitive(true);
        }
        self.headers.insert(name, value);
        Ok(self)
    }

    pub fn json<T: Serialize + ?Sized>(mut self, body: &T) -> Result<Self, NetworkError> {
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

    /// Cap the number of real top-level attempts this request may consume.
    ///
    /// A router that already spent part of a shared, absolute cancellation
    /// deadline across providers passes `1` so one provider cannot multiply the
    /// remaining budget. The effective ceiling is always the smaller of this value
    /// and `retry_policy.max_retries + 1`; tool modules stay at a single attempt
    /// regardless. The limit must be in `1..=101`.
    pub fn with_attempt_limit(mut self, limit: usize) -> Result<Self, NetworkError> {
        if limit == 0 || limit > MAX_ATTEMPT_LIMIT {
            return Err(NetworkError::new(
                NetworkErrorKind::InvalidRequest,
                "attempt limit must be between 1 and 101",
            ));
        }
        self.attempt_limit = Some(limit);
        Ok(self)
    }

    pub(crate) fn attempt_limit(&self) -> Option<usize> {
        self.attempt_limit
    }

    pub(crate) fn replayable(&self) -> bool {
        self.is_safe_method()
            || self.idempotency_key.as_ref().is_some_and(|key| {
                self.headers.get("idempotency-key") == Some(key)
                    && self.headers.get_all("idempotency-key").iter().count() == 1
            })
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

    #[test]
    fn attempt_limit_is_bounded_and_sensitive_headers_are_flagged() {
        let base = NetworkRequest::new(Method::GET, "https://example.com/").unwrap();
        assert!(base.clone().with_attempt_limit(0).is_err());
        assert!(base.clone().with_attempt_limit(102).is_err());
        assert_eq!(
            base.clone().with_attempt_limit(1).unwrap().attempt_limit(),
            Some(1)
        );
        assert_eq!(
            base.with_attempt_limit(101).unwrap().attempt_limit(),
            Some(101)
        );

        // Gemini's key must be flagged sensitive exactly like an Authorization
        // header so a cross-origin redirect hop strips it instead of forwarding it.
        let gemini = NetworkRequest::new(Method::GET, "https://example.com/")
            .unwrap()
            .header("x-goog-api-key", "secret-key")
            .unwrap();
        assert!(gemini
            .headers
            .get("x-goog-api-key")
            .expect("header present")
            .is_sensitive());
    }
}

use super::client::{attempt_timeout, check_budget, ModuleState};
use super::config::{ModuleConfig, RequestLimits};
use super::{
    policy, NetworkConfig, NetworkError, NetworkErrorKind, NetworkRequest, NetworkResponse,
    ProxyRoute, StrictSecurityMode,
};
use crate::tool::CancellationToken;
use reqwest::blocking::{Client, Response};
use reqwest::header::{HeaderMap, CONTENT_ENCODING, CONTENT_TYPE, LOCATION};
use reqwest::{Method, Proxy, StatusCode};
use std::io::Read;
use std::time::{Duration, Instant};

/// Callback that consumes streamed response bytes as they arrive.
type ChunkSink<'a> = &'a mut dyn FnMut(&[u8]) -> Result<(), NetworkError>;

pub(super) fn build_client(
    module: &ModuleConfig,
    route: &ProxyRoute,
    limits: &RequestLimits,
) -> Result<Client, NetworkError> {
    // Never inherit HTTP_PROXY, HTTPS_PROXY, ALL_PROXY, or NO_PROXY. Every route
    // is explicit and a failed proxy can never fall back to a direct connection.
    let mut builder = Client::builder()
        .no_proxy()
        // reqwest 0.12.15 has no retry-disable API. HTTP/1 plus no idle
        // pooling also closes hyper's implicit stale-connection retry path.
        // Explicit policy below is the only owner of retry/attempt budgets.
        .http1_only()
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .connect_timeout(Duration::from_millis(limits.connect_timeout_millis))
        .timeout(Duration::from_millis(limits.request_timeout_millis))
        .min_tls_version(reqwest::tls::Version::TLS_1_2);
    if let ProxyRoute::Proxy {
        url,
        username,
        password,
    } = route
    {
        let mut proxy = Proxy::all(url).map_err(|_| {
            NetworkError::new(
                NetworkErrorKind::InvalidConfiguration,
                "invalid proxy configuration",
            )
        })?;
        if let Some(username) = username {
            proxy = proxy.basic_auth(username, password.as_deref().unwrap_or_default());
        }
        builder = builder.proxy(proxy);
    }
    for anchor in &module.additional_root_certificates {
        builder = builder.add_root_certificate(anchor.certificate()?);
    }
    builder.build().map_err(|_| {
        NetworkError::new(
            NetworkErrorKind::InvalidConfiguration,
            "HTTP client could not be configured",
        )
    })
}

/// Buffered single attempt: exactly the behaviour `execute` relies on. A thin
/// wrapper so the redirect/trust/TLS logic has one owner.
pub(super) fn send_once(
    module: &ModuleState,
    config: &NetworkConfig,
    security: &StrictSecurityMode,
    request: &NetworkRequest,
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<NetworkResponse, NetworkError> {
    send_once_inner(
        module,
        config,
        security,
        request,
        deadline,
        cancellation,
        None,
    )
}

/// Single attempt that hands a 2xx body to `on_chunk` as bytes arrive. A non-2xx
/// response is still buffered under the configured size limits so an adapter can
/// classify the error, and the callback is never invoked for it.
pub(super) fn send_once_streaming(
    module: &ModuleState,
    config: &NetworkConfig,
    security: &StrictSecurityMode,
    request: &NetworkRequest,
    deadline: Instant,
    cancellation: &CancellationToken,
    on_chunk: &mut dyn FnMut(&[u8]) -> Result<(), NetworkError>,
) -> Result<NetworkResponse, NetworkError> {
    send_once_inner(
        module,
        config,
        security,
        request,
        deadline,
        cancellation,
        Some(on_chunk),
    )
}

/// Shared send path. `on_chunk` selects streaming delivery for successful
/// responses; every redirect hop, destination re-validation, budget check and
/// size ceiling applies identically with or without a callback.
fn send_once_inner(
    module: &ModuleState,
    config: &NetworkConfig,
    security: &StrictSecurityMode,
    request: &NetworkRequest,
    deadline: Instant,
    cancellation: &CancellationToken,
    mut on_chunk: Option<ChunkSink<'_>>,
) -> Result<NetworkResponse, NetworkError> {
    let mut current = request.clone();
    let mut redirects = 0;
    loop {
        let remaining = check_budget(cancellation, deadline)?;
        policy::validate_destination(&current.url, config, security.is_enabled(), &module.route)?;
        let mut response = module
            .client
            .request(current.method.clone(), current.url.clone())
            .headers(current.headers.clone())
            .body(current.body.clone())
            .timeout(attempt_timeout(&config.limits, &current, remaining))
            .send()
            .map_err(|e| {
                let mut error =
                    super::error::transport_error(&e, !matches!(module.route, ProxyRoute::Direct));
                // A connect failure on a later hop does not mean the original
                // request was never sent (e.g. POST -> 303 -> failed GET).
                if redirects > 0 {
                    error.request_not_sent = false;
                }
                error
            })?;
        check_budget(cancellation, deadline)?;
        let status = response.status();
        if is_redirect(status) && response.headers().contains_key(LOCATION) {
            if redirects >= config.limits.max_redirects {
                return Err(NetworkError::new(
                    NetworkErrorKind::Redirect,
                    "redirect limit exceeded",
                ));
            }
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|h| h.to_str().ok())
                .ok_or_else(|| {
                    NetworkError::new(NetworkErrorKind::Redirect, "invalid redirect location")
                })?;
            current = redirected_request(&current, status, location)?;
            redirects += 1;
            // Drop the old response without buffering an arbitrary redirect body.
            // The next hop always rechecks transport and trust policy.
            continue;
        }
        let headers = response.headers().clone();
        // Only a successful response is streamed. Non-2xx bodies are buffered so
        // the adapter can classify them, and the callback stays untouched.
        let stream_sink = if status.is_success() {
            on_chunk.as_mut()
        } else {
            None
        };
        if let Some(sink) = stream_sink {
            stream_body(
                &mut response,
                config.limits.max_response_bytes,
                &mut **sink,
                cancellation,
                deadline,
            )
            .map_err(NetworkError::started_response)?;
            return Ok(NetworkResponse {
                status,
                headers,
                body: Vec::new(),
                attempts: 0,
                redirects,
            });
        }
        let body = read_body(
            &mut response,
            config.limits.max_response_bytes,
            cancellation,
            deadline,
        )?;
        return Ok(NetworkResponse {
            status,
            headers,
            body,
            attempts: 0,
            redirects,
        });
    }
}

fn is_redirect(status: StatusCode) -> bool {
    matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
}

fn redirected_request(
    current: &NetworkRequest,
    status: StatusCode,
    location: &str,
) -> Result<NetworkRequest, NetworkError> {
    if location.len() > 16_384
        || location
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(NetworkError::new(
            NetworkErrorKind::Redirect,
            "invalid redirect location",
        ));
    }
    let target = current
        .url
        .join(location)
        .map_err(|_| NetworkError::new(NetworkErrorKind::Redirect, "invalid redirect location"))?;
    policy::validate_url_shape(&target)?;
    if current.url.scheme() == "https" && target.scheme() != "https" {
        return Err(NetworkError::new(
            NetworkErrorKind::Forbidden,
            "HTTPS downgrade redirects are forbidden",
        ));
    }
    let mut next = current.clone();
    // Only 303 explicitly changes an unsafe request into a retrieval. Do not
    // silently turn POST into GET on ambiguous 301/302 responses.
    if status == StatusCode::SEE_OTHER && current.method != Method::HEAD {
        next.method = Method::GET;
        next.body.clear();
        next.headers.remove(CONTENT_TYPE);
        next.headers.remove(CONTENT_ENCODING);
        next.headers.remove("idempotency-key");
        next.idempotency_key = None;
    } else if !current.replayable() {
        return Err(NetworkError::new(
            NetworkErrorKind::Redirect,
            "redirect would replay a non-idempotent request",
        ));
    }
    if !policy::same_origin(&current.url, &target) {
        if !next.body.is_empty() || !next.is_safe_method() {
            return Err(NetworkError::new(
                NetworkErrorKind::Forbidden,
                "cross-origin redirects cannot forward request bodies",
            ));
        }
        // An allowlist, not a list of guessed secret header names. This also
        // strips cookies, custom API tokens, proxy credentials and idempotency.
        let mut headers = HeaderMap::new();
        for name in ["accept", "accept-language", "user-agent"] {
            for value in next.headers.get_all(name) {
                if !value.is_sensitive() {
                    headers.append(name, value.clone());
                }
            }
        }
        next.headers = headers;
        next.idempotency_key = None;
    }
    next.url = target;
    Ok(next)
}

fn read_body(
    response: &mut Response,
    limit: usize,
    cancellation: &CancellationToken,
    deadline: Instant,
) -> Result<Vec<u8>, NetworkError> {
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(NetworkError::new(
            NetworkErrorKind::ResponseTooLarge,
            "response exceeds configured size limit",
        ));
    }
    let mut body = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        check_budget(cancellation, deadline)?;
        // Read one extra byte at the boundary so a chunked/unknown length body
        // cannot hide behind a missing or dishonest Content-Length header.
        let read_size = buffer
            .len()
            .min(limit.saturating_sub(body.len()).saturating_add(1));
        let count = response.read(&mut buffer[..read_size]).map_err(|error| {
            check_budget(cancellation, deadline)
                .err()
                .unwrap_or_else(|| super::error::body_error(&error))
        })?;
        check_budget(cancellation, deadline)?;
        if count == 0 {
            return Ok(body);
        }
        if count > limit.saturating_sub(body.len()) {
            return Err(NetworkError::new(
                NetworkErrorKind::ResponseTooLarge,
                "response exceeds configured size limit",
            ));
        }
        body.extend_from_slice(&buffer[..count]);
    }
}

/// Stream a 2xx body to `on_chunk` as it arrives, enforcing the same size ceiling
/// as [`read_body`]. The number of callback invocations is bounded too: every
/// delivered chunk carries at least one byte and the running total never exceeds
/// `limit`, so `chunks <= limit`. A callback error stops the read immediately and
/// is propagated unchanged; the caller has already observed those bytes.
fn stream_body(
    response: &mut Response,
    limit: usize,
    on_chunk: &mut dyn FnMut(&[u8]) -> Result<(), NetworkError>,
    cancellation: &CancellationToken,
    deadline: Instant,
) -> Result<(), NetworkError> {
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(NetworkError::new(
            NetworkErrorKind::ResponseTooLarge,
            "response exceeds configured size limit",
        ));
    }
    let mut buffer = [0_u8; 8192];
    let mut received = 0_usize;
    let mut chunks = 0_usize;
    let max_chunks = limit.max(1);
    loop {
        check_budget(cancellation, deadline)?;
        // Read one extra byte at the boundary so a chunked/unknown length body
        // cannot hide behind a missing or dishonest Content-Length header.
        let read_size = buffer
            .len()
            .min(limit.saturating_sub(received).saturating_add(1));
        let count = response.read(&mut buffer[..read_size]).map_err(|error| {
            check_budget(cancellation, deadline)
                .err()
                .unwrap_or_else(|| super::error::body_error(&error))
        })?;
        check_budget(cancellation, deadline)?;
        if count == 0 {
            return Ok(());
        }
        if count > limit.saturating_sub(received) {
            return Err(NetworkError::new(
                NetworkErrorKind::ResponseTooLarge,
                "response exceeds configured size limit",
            ));
        }
        chunks = chunks.saturating_add(1);
        if chunks > max_chunks {
            return Err(NetworkError::new(
                NetworkErrorKind::ResponseTooLarge,
                "response delivered too many chunks",
            ));
        }
        on_chunk(&buffer[..count])?;
        received += count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects_strip_arbitrary_credentials_and_reject_downgrades() {
        let request = NetworkRequest::new(Method::GET, "https://one.example/path")
            .unwrap()
            .header("authorization", "Bearer secret")
            .unwrap()
            .header("x-unrecognized-token", "private")
            .unwrap()
            .header("accept", "application/json")
            .unwrap();
        let next =
            redirected_request(&request, StatusCode::FOUND, "https://two.example/next").unwrap();
        assert_eq!(next.headers.len(), 1);
        assert!(next.headers.contains_key("accept"));
        assert!(redirected_request(&request, StatusCode::FOUND, "http://one.example/").is_err());
        assert!(redirected_request(
            &request,
            StatusCode::FOUND,
            "https://user:secret@two.example/"
        )
        .is_err());
    }

    #[test]
    fn unsafe_redirects_are_not_implicit_retries() {
        let request = NetworkRequest::new(Method::POST, "https://one.example/path")
            .unwrap()
            .json(&serde_json::json!({"action":"execute"}))
            .unwrap();
        assert!(redirected_request(&request, StatusCode::TEMPORARY_REDIRECT, "/next").is_err());
        let next = redirected_request(&request, StatusCode::SEE_OTHER, "/next").unwrap();
        assert_eq!(next.method, Method::GET);
        assert!(next.body.is_empty());
        let replayable = request.with_idempotency_key("supported").unwrap();
        assert!(redirected_request(
            &replayable,
            StatusCode::TEMPORARY_REDIRECT,
            "https://two.example/"
        )
        .is_err());
    }
}

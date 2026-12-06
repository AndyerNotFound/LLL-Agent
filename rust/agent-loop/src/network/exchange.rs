use super::client::ModuleState;
use super::config::{ModuleConfig, RequestLimits};
use super::runtime::Budget;
use super::stream::OpenResponse;
use super::{
    policy, upload, NetworkConfig, NetworkError, NetworkErrorKind, NetworkRequest, ProxyRoute,
    StrictSecurityMode,
};
use reqwest::header::{HeaderMap, CONTENT_ENCODING, CONTENT_TYPE, LOCATION};
use reqwest::{Client, Method, Proxy, StatusCode};
use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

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

pub(super) async fn send_once(
    module: &ModuleState,
    config: &NetworkConfig,
    security: &StrictSecurityMode,
    request: &NetworkRequest,
    workers: &Arc<Semaphore>,
    budget: &Budget,
) -> Result<OpenResponse, NetworkError> {
    let configured = Duration::from_millis(config.limits.request_timeout_millis);
    let attempt_deadline = Instant::now() + request.timeout.unwrap_or(configured).min(configured);
    let event_deadline = if request.event_stream {
        Instant::now() + Duration::from_millis(config.io.event_stream_lifetime_millis)
    } else {
        attempt_deadline
    };
    let mut current = Cow::Borrowed(request);
    let mut redirects = 0;
    const ATTEMPT_TIMEOUT: &str = "network attempt timed out";
    loop {
        budget.check_until(attempt_deadline, ATTEMPT_TIMEOUT)?;
        policy::validate_destination(&current.url, config, security.is_enabled(), &module.route)?;
        let upload = budget
            .wait_until(
                attempt_deadline,
                ATTEMPT_TIMEOUT,
                upload::prepare(current.upload.as_ref(), &current.body, workers, config),
            )
            .await??;
        let remaining = budget.check_until(attempt_deadline, ATTEMPT_TIMEOUT)?;
        // Acquiring an upload worker can wait. Recheck live transport policy
        // before handing the request to HTTP.
        if upload.status.is_some() {
            policy::validate_destination(
                &current.url,
                config,
                security.is_enabled(),
                &module.route,
            )?;
        }
        let response = budget
            .wait_until(
                attempt_deadline,
                ATTEMPT_TIMEOUT,
                module
                    .client
                    .request(current.method.clone(), current.url.clone())
                    .headers(current.headers.clone())
                    .body(upload.body)
                    .timeout(if request.event_stream {
                        event_deadline.saturating_duration_since(Instant::now())
                    } else {
                        remaining
                    })
                    .send(),
            )
            .await?
            .map_err(|error| {
                if let Some(usage_error) = upload.status.as_ref().and_then(|status| status.error())
                {
                    return usage_error;
                }
                let mut error = super::error::transport_error(
                    &error,
                    !matches!(module.route, ProxyRoute::Direct),
                );
                // A connect failure on a later hop does not mean the original
                // request was never sent (e.g. POST -> 303 -> failed GET).
                if redirects > 0 {
                    error.request_not_sent = false;
                }
                error
            })?;
        let status = response.status();
        if let Some(upload_status) = &upload.status {
            if let Some(error) = upload_status.error() {
                return Err(error);
            }
            if status.is_success() {
                upload_status.require_complete()?;
            }
        }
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
                .and_then(|header| header.to_str().ok())
                .ok_or_else(|| {
                    NetworkError::new(NetworkErrorKind::Redirect, "invalid redirect location")
                })?;
            current = Cow::Owned(redirected_request(&current, status, location)?);
            redirects += 1;
            // Drop the old response without buffering an arbitrary redirect body.
            continue;
        }
        let event_stream = request.event_stream
            && response.status().is_success()
            && response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| {
                    value
                        .split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .eq_ignore_ascii_case("text/event-stream")
                });
        return OpenResponse::new(
            response,
            redirects,
            if event_stream {
                None
            } else {
                Some(config.limits.max_response_bytes)
            },
            &config.io,
            if event_stream {
                event_deadline
            } else {
                attempt_deadline
            },
        );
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
        next.clear_body();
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
        if next.upload.is_some() || !next.body.is_empty() || !next.is_safe_method() {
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
    fn redirect_replay_obeys_stream_reopen_and_origin_rules() {
        let url = "https://one.example/start";
        let stream = NetworkRequest::new(Method::POST, url)
            .unwrap()
            .stream_body(std::io::Cursor::new(b"one shot"))
            .with_idempotency_key("supported")
            .unwrap();
        let error = redirected_request(&stream, StatusCode::TEMPORARY_REDIRECT, "/next")
            .expect_err("a one-shot stream cannot be reopened");
        assert_eq!(error.kind, NetworkErrorKind::Redirect);
        let next = redirected_request(&stream, StatusCode::SEE_OTHER, "/next").unwrap();
        assert_eq!(next.method, Method::GET);
        assert!(next.upload.is_none());

        let safe = NetworkRequest::new(Method::GET, url)
            .unwrap()
            .json_stream(vec![1, 2])
            .unwrap();
        let error = redirected_request(&safe, StatusCode::FOUND, "https://two.example/")
            .expect_err("even a safe method cannot forward a stream to another origin");
        assert_eq!(error.kind, NetworkErrorKind::Forbidden);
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

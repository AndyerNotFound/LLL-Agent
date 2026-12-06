use super::{
    Backoff, ModuleKind, NetworkError, NetworkErrorKind, NetworkRequest, RetryErrorKind,
    RetryPolicy,
};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use std::time::{Duration, SystemTime};

pub(super) fn retry_error(
    kind: ModuleKind,
    policy: &RetryPolicy,
    request: &NetworkRequest,
    error: &NetworkError,
) -> bool {
    if kind == ModuleKind::Tool
        || !request.can_reopen_body()
        || (!request.replayable() && !error.request_not_sent)
    {
        return false;
    }
    let category = match error.kind {
        NetworkErrorKind::Connect => RetryErrorKind::Connect,
        NetworkErrorKind::Timeout => RetryErrorKind::Timeout,
        NetworkErrorKind::Connection => RetryErrorKind::Connection,
        NetworkErrorKind::ResponseBody => RetryErrorKind::ResponseBody,
        NetworkErrorKind::Proxy => RetryErrorKind::Proxy,
        _ => return false,
    };
    policy.retry_errors.contains(&category)
}

pub(super) fn retry_status(
    kind: ModuleKind,
    policy: &RetryPolicy,
    request: &NetworkRequest,
    status: u16,
) -> bool {
    kind == ModuleKind::Agent
        && request.replayable()
        && !matches!(status, 401 | 403 | 407)
        && policy.retry_statuses.contains(&status)
}

/// Retry-After is a lower bound, not a value to cap down to local backoff. If it
/// does not fit the total deadline, the caller returns the last response/error.
pub(super) fn delay(
    policy: &RetryPolicy,
    retry_index: usize,
    headers: Option<&HeaderMap>,
    now: SystemTime,
) -> Duration {
    let multiplier = match policy.backoff {
        Backoff::Fixed => 1,
        Backoff::Exponential => 1_u64
            .checked_shl(retry_index.min(63) as u32)
            .unwrap_or(u64::MAX),
    };
    let mut millis = policy
        .initial_interval_millis
        .saturating_mul(multiplier)
        .min(policy.max_interval_millis);
    if policy.jitter && millis > 1 {
        millis = fastrand::u64(millis / 2..=millis);
    }
    let backoff = Duration::from_millis(millis);
    if !policy.respect_retry_after {
        return backoff;
    }
    let server = headers
        .and_then(|h| h.get(RETRY_AFTER))
        .and_then(|h| h.to_str().ok())
        .and_then(|raw| {
            if let Ok(seconds) = raw.trim().parse::<u64>() {
                Some(Duration::from_secs(seconds))
            } else {
                httpdate::parse_http_date(raw)
                    .ok()
                    .map(|at| at.duration_since(now).unwrap_or_default())
            }
        })
        .unwrap_or_default();
    backoff.max(server)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::{header::HeaderValue, Method};

    #[test]
    fn tools_and_permanent_errors_cannot_be_retried_even_if_policy_is_permissive() {
        let policy = RetryPolicy::default();
        let request = NetworkRequest::new(Method::GET, "https://example.com").unwrap();
        let connect = NetworkError::new(NetworkErrorKind::Connect, "connect").before_send();
        assert!(!retry_error(ModuleKind::Tool, &policy, &request, &connect));
        assert!(!retry_status(ModuleKind::Tool, &policy, &request, 503));
        for kind in [
            NetworkErrorKind::Certificate,
            NetworkErrorKind::Forbidden,
            NetworkErrorKind::InvalidRequest,
            NetworkErrorKind::Cancelled,
        ] {
            assert!(!retry_error(
                ModuleKind::Agent,
                &policy,
                &request,
                &NetworkError::new(kind, "failure")
            ));
        }
    }

    #[test]
    fn post_is_only_retryable_before_send_or_with_explicit_idempotency() {
        let request = NetworkRequest::new(Method::POST, "https://example.com").unwrap();
        let policy = RetryPolicy::default();
        assert!(!retry_status(ModuleKind::Agent, &policy, &request, 503));
        let timeout = NetworkError::new(NetworkErrorKind::Timeout, "timeout");
        assert!(!retry_error(ModuleKind::Agent, &policy, &request, &timeout));
        let connect = NetworkError::new(NetworkErrorKind::Connect, "connect").before_send();
        assert!(retry_error(ModuleKind::Agent, &policy, &request, &connect));
        let request = request.with_idempotency_key("supported-by-server").unwrap();
        assert!(retry_status(ModuleKind::Agent, &policy, &request, 503));
        assert!(!retry_status(ModuleKind::Agent, &policy, &request, 401));
    }

    #[test]
    fn delay_is_bounded_and_honors_both_retry_after_formats() {
        let policy = RetryPolicy {
            jitter: false,
            ..RetryPolicy::default()
        };
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
        assert_eq!(delay(&policy, 0, None, now), Duration::from_millis(200));
        assert_eq!(delay(&policy, 100, None, now), Duration::from_millis(5000));
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("20"));
        assert_eq!(
            delay(&policy, 0, Some(&headers), now),
            Duration::from_secs(20)
        );
        headers.insert(
            RETRY_AFTER,
            HeaderValue::from_str(&httpdate::fmt_http_date(now + Duration::from_secs(30))).unwrap(),
        );
        assert_eq!(
            delay(&policy, 0, Some(&headers), now),
            Duration::from_secs(30)
        );
    }
}

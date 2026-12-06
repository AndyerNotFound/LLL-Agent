use super::error::body_error;
use super::runtime::{Budget, NetworkRuntime};
use super::{NetworkError, NetworkErrorKind, NetworkIoConfig, NetworkResponse};
use bytes::Bytes;
use reqwest::header::HeaderMap;
use reqwest::{Response, StatusCode};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::OwnedSemaphorePermit;

/// Pull chunks from a response without buffering the whole body. Drop the
/// response to stop reading and release its in-flight request slot. Transport
/// never retries or replays an exchange after handing out this handle.
pub struct NetworkStreamResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub attempts: usize,
    pub redirects: usize,
    body: Option<ResponseBody>,
    runtime: Arc<NetworkRuntime>,
    budget: Arc<Budget>,
    permit: Option<OwnedSemaphorePermit>,
    failure: Option<NetworkError>,
}

impl NetworkStreamResponse {
    pub(super) fn new(
        response: OpenResponse,
        attempts: usize,
        runtime: Arc<NetworkRuntime>,
        budget: Arc<Budget>,
        permit: OwnedSemaphorePermit,
    ) -> Self {
        Self {
            status: response.status,
            headers: response.headers,
            attempts,
            redirects: response.redirects,
            body: Some(response.body),
            runtime,
            budget,
            permit: Some(permit),
            failure: None,
        }
    }

    /// Returns the next chunk, at most `NetworkIoConfig::download_buffer_bytes`
    /// long, or `None` at EOF. A body error closes the response and is retained.
    pub fn next_chunk(&mut self) -> Result<Option<Bytes>, NetworkError> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        let Some(mut body) = self.body.take() else {
            return Ok(None);
        };
        let budget = self.budget.clone();
        match self.runtime.run(async move {
            let chunk = body.next(&budget).await?;
            Ok((body, chunk))
        }) {
            Ok((body, Some(bytes))) => {
                self.body = Some(body);
                Ok(Some(bytes))
            }
            Ok((_, None)) => {
                drop(self.permit.take());
                Ok(None)
            }
            Err(error) => {
                drop(self.permit.take());
                let error = error.with_attempts(self.attempts);
                self.failure = Some(error.clone());
                Err(error)
            }
        }
    }

    /// Collect the unread part of this body under the same response-size limit.
    pub fn collect(mut self) -> Result<NetworkResponse, NetworkError> {
        if self
            .body
            .as_ref()
            .is_some_and(|body| body.remaining.is_none())
        {
            return Err(NetworkError::new(
                NetworkErrorKind::InvalidRequest,
                "event streams must be consumed as bounded events",
            ));
        }
        if let Some(error) = self.failure.take() {
            return Err(error);
        }
        let body = match self.body.take() {
            Some(mut body) => {
                let budget = self.budget.clone();
                self.runtime
                    .run(async move { body.read_all(&budget).await })
                    .map_err(|error| error.with_attempts(self.attempts))?
            }
            None => Vec::new(),
        };
        Ok(NetworkResponse {
            status: self.status,
            headers: self.headers,
            body,
            attempts: self.attempts,
            redirects: self.redirects,
        })
    }
}

impl fmt::Debug for NetworkStreamResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetworkStreamResponse")
            .field("status", &self.status)
            .field("attempts", &self.attempts)
            .field("redirects", &self.redirects)
            .finish_non_exhaustive()
    }
}

pub(super) struct OpenResponse {
    pub(super) status: StatusCode,
    pub(super) headers: HeaderMap,
    pub(super) redirects: usize,
    body: ResponseBody,
}

impl OpenResponse {
    pub(super) fn new(
        response: Response,
        redirects: usize,
        max_bytes: Option<usize>,
        io: &NetworkIoConfig,
        attempt_deadline: Instant,
    ) -> Result<Self, NetworkError> {
        if response
            .content_length()
            .is_some_and(|size| max_bytes.is_some_and(|limit| size > limit as u64))
        {
            return Err(response_too_large());
        }
        Ok(Self {
            status: response.status(),
            headers: response.headers().clone(),
            redirects,
            body: ResponseBody {
                response,
                pending: Bytes::new(),
                remaining: max_bytes,
                chunk_bytes: io.download_buffer_bytes,
                idle_timeout: Duration::from_millis(if max_bytes.is_none() {
                    io.event_stream_idle_timeout_millis
                } else {
                    io.stream_idle_timeout_millis
                }),
                attempt_deadline,
            },
        })
    }

    pub(super) async fn collect(
        mut self,
        budget: &Budget,
        attempts: usize,
    ) -> Result<NetworkResponse, NetworkError> {
        let body = self.body.read_all(budget).await?;
        Ok(NetworkResponse {
            status: self.status,
            headers: self.headers,
            body,
            attempts,
            redirects: self.redirects,
        })
    }
}

struct ResponseBody {
    response: Response,
    pending: Bytes,
    remaining: Option<usize>,
    chunk_bytes: usize,
    idle_timeout: Duration,
    attempt_deadline: Instant,
}

impl ResponseBody {
    async fn next(&mut self, budget: &Budget) -> Result<Option<Bytes>, NetworkError> {
        budget.check_until(self.attempt_deadline, "network attempt timed out")?;
        let idle_deadline = Instant::now() + self.idle_timeout;
        while self.pending.is_empty() {
            let (deadline, message) = if self.attempt_deadline <= idle_deadline {
                (self.attempt_deadline, "network attempt timed out")
            } else {
                (idle_deadline, "response stream went idle")
            };
            let Some(chunk) = budget
                .wait_until(deadline, message, self.response.chunk())
                .await?
                .map_err(|error| body_error(&error))?
            else {
                return Ok(None);
            };
            self.pending = chunk;
        }
        if self.remaining == Some(0) {
            return Err(response_too_large());
        }
        let take = self
            .pending
            .len()
            .min(self.chunk_bytes)
            .min(self.remaining.unwrap_or(usize::MAX));
        if let Some(remaining) = &mut self.remaining {
            *remaining -= take;
        }
        Ok(Some(self.pending.split_to(take)))
    }

    async fn read_all(&mut self, budget: &Budget) -> Result<Vec<u8>, NetworkError> {
        if self.remaining.is_none() {
            return Err(NetworkError::new(
                NetworkErrorKind::InvalidRequest,
                "event streams must be consumed as bounded events",
            ));
        }
        let mut body = Vec::new();
        while let Some(chunk) = self.next(budget).await? {
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

fn response_too_large() -> NetworkError {
    NetworkError::new(
        NetworkErrorKind::ResponseTooLarge,
        "response exceeds configured size limit",
    )
}

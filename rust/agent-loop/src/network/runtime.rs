use super::{NetworkError, NetworkErrorKind, NetworkIoConfig, RequestLimits};
use crate::tool::CancellationToken;
use std::future::Future;
use std::pin::pin;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::Semaphore;

const CANCELLATION_INTERVAL: Duration = Duration::from_millis(20);

/// One HTTP runtime for all registered modules. Synchronous callers wait on a
/// channel, so hosts can also call this API from outside or inside their own runtime.
pub(super) struct NetworkRuntime {
    runtime: Option<Runtime>,
    pub(super) requests: Arc<Semaphore>,
    pub(super) upload_workers: Arc<Semaphore>,
}

impl NetworkRuntime {
    pub(super) fn new(io: &NetworkIoConfig) -> Result<Self, NetworkError> {
        let runtime = Builder::new_multi_thread()
            .enable_all()
            .thread_name("lll-network")
            .worker_threads(io.worker_threads)
            // Blocking JSON/Read producers have their own admission limit. Leave
            // capacity in Tokio's blocking pool for system DNS resolution.
            .max_blocking_threads(io.max_in_flight_requests + io.worker_threads)
            .build()
            .map_err(|_| {
                NetworkError::new(
                    NetworkErrorKind::InvalidConfiguration,
                    "network runtime could not be started",
                )
            })?;
        Ok(Self {
            runtime: Some(runtime),
            requests: Arc::new(Semaphore::new(io.max_in_flight_requests)),
            upload_workers: Arc::new(Semaphore::new(io.max_in_flight_requests)),
        })
    }

    pub(super) fn run<T: Send + 'static>(
        &self,
        operation: impl Future<Output = Result<T, NetworkError>> + Send + 'static,
    ) -> Result<T, NetworkError> {
        let (sender, receiver) = mpsc::channel();
        let _task = self
            .runtime
            .as_ref()
            .expect("live network runtime")
            .spawn(async move {
                let _ = sender.send(operation.await);
            });
        receiver.recv().map_err(|_| worker_stopped())?
    }
}

impl Drop for NetworkRuntime {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            // Shutdown may originate from an async host or from one of our own
            // workers. It must not block waiting for user-supplied I/O.
            runtime.shutdown_background();
        }
    }
}

pub(super) fn worker_stopped() -> NetworkError {
    NetworkError::new(NetworkErrorKind::Connection, "network worker stopped")
}

pub(super) struct Budget {
    cancellation: CancellationToken,
    deadline: Instant,
}

impl Budget {
    pub(super) fn new(limits: &RequestLimits, cancellation: CancellationToken) -> Self {
        let timeout = Duration::from_millis(limits.total_timeout_millis);
        Self::with_duration(timeout, cancellation)
    }

    pub(super) fn with_duration(timeout: Duration, cancellation: CancellationToken) -> Self {
        let remaining = cancellation.remaining_time().unwrap_or(timeout);
        Self {
            cancellation,
            deadline: Instant::now() + timeout.min(remaining),
        }
    }

    pub(super) fn check(&self) -> Result<Duration, NetworkError> {
        let now = Instant::now();
        if self.cancellation.is_timed_out() || now >= self.deadline {
            return Err(NetworkError::new(
                NetworkErrorKind::DeadlineExceeded,
                "network deadline exceeded",
            ));
        }
        if self.cancellation.is_cancelled() {
            return Err(NetworkError::new(
                NetworkErrorKind::Cancelled,
                "network request cancelled",
            ));
        }
        Ok(self.deadline.saturating_duration_since(now))
    }

    pub(super) fn check_until(
        &self,
        deadline: Instant,
        message: &'static str,
    ) -> Result<Duration, NetworkError> {
        let remaining = self.check()?;
        let attempt_remaining = deadline.saturating_duration_since(Instant::now());
        if attempt_remaining.is_zero() {
            return Err(NetworkError::new(NetworkErrorKind::Timeout, message));
        }
        Ok(remaining.min(attempt_remaining))
    }

    pub(super) async fn wait_until<F: Future>(
        &self,
        deadline: Instant,
        message: &'static str,
        future: F,
    ) -> Result<F::Output, NetworkError> {
        self.check_until(deadline, message)?;
        let result = self
            .wait(tokio::time::timeout_at(deadline.into(), future))
            .await?;
        self.check_until(deadline, message)?;
        result.map_err(|_| NetworkError::new(NetworkErrorKind::Timeout, message))
    }

    /// Poll the existing inherited cancellation token without restarting the
    /// underlying future when the short polling timer expires.
    pub(super) async fn wait<F: Future>(&self, future: F) -> Result<F::Output, NetworkError> {
        let mut future = pin!(future);
        loop {
            let slice = self.check()?.min(CANCELLATION_INTERVAL);
            if let Ok(output) = tokio::time::timeout(slice, future.as_mut()).await {
                self.check()?;
                return Ok(output);
            }
        }
    }
}

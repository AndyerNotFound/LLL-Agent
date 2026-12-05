use super::config::{ModuleConfig, RequestLimits};
use super::{
    policy, retry, ModuleKind, NetworkConfig, NetworkError, NetworkErrorKind, NetworkRequest,
    NetworkResponse, ProxyRoute,
};
use crate::tool::CancellationToken;
use reqwest::blocking::Client;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// Share this handle with the host's security module. Changes are observed before
/// every new attempt/redirect, not just when the HTTP client is constructed.
#[derive(Clone, Default, Debug)]
pub struct StrictSecurityMode(Arc<AtomicBool>);

impl StrictSecurityMode {
    pub fn new(enabled: bool) -> Self {
        Self(Arc::new(AtomicBool::new(enabled)))
    }

    pub fn is_enabled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.0.store(enabled, Ordering::Release);
    }
}

#[derive(Clone)]
pub struct NetworkClient {
    inner: Arc<NetworkInner>,
}

struct NetworkInner {
    config: NetworkConfig,
    security: StrictSecurityMode,
    modules: BTreeMap<String, Arc<ModuleState>>,
}

impl std::fmt::Debug for NetworkClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkClient")
            .field("modules", &self.inner.modules.len())
            .field("strict_security", &self.inner.security.is_enabled())
            .finish()
    }
}

pub(super) struct ModuleState {
    pub(super) config: ModuleConfig,
    pub(super) route: ProxyRoute,
    pub(super) client: Client,
}

impl NetworkClient {
    pub fn new(config: NetworkConfig) -> Result<Self, NetworkError> {
        let security = StrictSecurityMode::new(config.strict_security);
        Self::with_security_mode(config, security)
    }

    /// The external security state is authoritative. The standalone `new`
    /// constructor initializes that state from `config.strict_security`.
    pub fn with_security_mode(
        config: NetworkConfig,
        security: StrictSecurityMode,
    ) -> Result<Self, NetworkError> {
        config.validate()?;
        let mut modules = BTreeMap::new();
        for (id, module) in &config.modules {
            let route = module
                .proxy
                .clone()
                .unwrap_or_else(|| config.default_proxy.clone());
            let client = super::exchange::build_client(module, &route, &config.limits)?;
            modules.insert(
                id.clone(),
                Arc::new(ModuleState {
                    config: module.clone(),
                    route,
                    client,
                }),
            );
        }
        Ok(Self {
            inner: Arc::new(NetworkInner {
                config,
                security,
                modules,
            }),
        })
    }

    pub fn security_mode(&self) -> StrictSecurityMode {
        self.inner.security.clone()
    }

    pub fn module(&self, id: &str) -> Result<ModuleClient, NetworkError> {
        let state = self.inner.modules.get(id).cloned().ok_or_else(|| {
            NetworkError::new(
                NetworkErrorKind::UnknownModule,
                "network module is not registered",
            )
        })?;
        Ok(ModuleClient {
            network: self.clone(),
            state,
        })
    }

    pub fn tool_module(&self, id: &str) -> Result<ModuleClient, NetworkError> {
        self.module_of_kind(id, ModuleKind::Tool)
    }

    pub fn agent_module(&self, id: &str) -> Result<ModuleClient, NetworkError> {
        self.module_of_kind(id, ModuleKind::Agent)
    }

    fn module_of_kind(&self, id: &str, kind: ModuleKind) -> Result<ModuleClient, NetworkError> {
        let module = self.module(id)?;
        if module.kind() != kind {
            return Err(NetworkError::new(
                NetworkErrorKind::Forbidden,
                "network module has the wrong caller class",
            ));
        }
        Ok(module)
    }
}

/// A host-bound module identity. Neither the request nor proxy selection can
/// change whether this handle is a tool or an agent.
#[derive(Clone)]
pub struct ModuleClient {
    network: NetworkClient,
    state: Arc<ModuleState>,
}

impl std::fmt::Debug for ModuleClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModuleClient")
            .field("kind", &self.kind())
            .finish()
    }
}

impl ModuleClient {
    pub fn kind(&self) -> ModuleKind {
        self.state.config.kind
    }

    pub fn execute(
        &self,
        request: NetworkRequest,
        cancellation: &CancellationToken,
    ) -> Result<NetworkResponse, NetworkError> {
        policy::validate_request(&request)?;
        policy::validate_destination(
            &request.url,
            &self.network.inner.config,
            self.network.inner.security.is_enabled(),
            &self.state.route,
        )?;
        let limits = &self.network.inner.config.limits;
        let mut total_timeout = Duration::from_millis(limits.total_timeout_millis);
        if let Some(remaining) = cancellation.remaining_time() {
            total_timeout = total_timeout.min(remaining);
        }
        let deadline = Instant::now().checked_add(total_timeout).ok_or_else(|| {
            NetworkError::new(
                NetworkErrorKind::InvalidConfiguration,
                "network timeout is too large",
            )
        })?;
        let policy = &self.state.config.retry;
        // Caller class is enforced here even when a persisted tool config has a
        // nonzero retry count. A proxy route never changes this classification.
        let max_retries = if self.kind() == ModuleKind::Tool {
            0
        } else {
            policy.max_retries
        };
        let mut attempts = 0;
        loop {
            check_budget(cancellation, deadline).map_err(|e| e.with_attempts(attempts))?;
            attempts += 1;
            let result = super::exchange::send_once(
                &self.state,
                &self.network.inner.config,
                &self.network.inner.security,
                &request,
                deadline,
                cancellation,
            )
            .map(|mut response| {
                response.attempts = attempts;
                response
            })
            .map_err(|error| error.with_attempts(attempts));
            let can_retry = match &result {
                Ok(response) => {
                    retry::retry_status(self.kind(), policy, &request, response.status.as_u16())
                }
                Err(error) => retry::retry_error(self.kind(), policy, &request, error),
            };
            if !can_retry || attempts > max_retries {
                return result;
            }
            let headers = result.as_ref().ok().map(|r| &r.headers);
            let delay = retry::delay(policy, attempts - 1, headers, SystemTime::now());
            if delay >= deadline.saturating_duration_since(Instant::now()) {
                return result;
            }
            wait_for_retry(delay, cancellation, deadline).map_err(|e| e.with_attempts(attempts))?;
        }
    }
}

pub(super) fn check_budget(
    cancellation: &CancellationToken,
    deadline: Instant,
) -> Result<Duration, NetworkError> {
    if cancellation.is_timed_out() || Instant::now() >= deadline {
        return Err(NetworkError::new(
            NetworkErrorKind::DeadlineExceeded,
            "network deadline exceeded",
        ));
    }
    if cancellation.is_cancelled() {
        return Err(NetworkError::new(
            NetworkErrorKind::Cancelled,
            "network request cancelled",
        ));
    }
    Ok(deadline.saturating_duration_since(Instant::now()))
}

fn wait_for_retry(
    delay: Duration,
    cancellation: &CancellationToken,
    deadline: Instant,
) -> Result<(), NetworkError> {
    let end = Instant::now()
        .checked_add(delay)
        .unwrap_or(deadline)
        .min(deadline);
    loop {
        check_budget(cancellation, deadline)?;
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}

pub(super) fn attempt_timeout(
    limits: &RequestLimits,
    request: &NetworkRequest,
    remaining: Duration,
) -> Duration {
    let configured = Duration::from_millis(limits.request_timeout_millis);
    request
        .timeout
        .unwrap_or(configured)
        .min(configured)
        .min(remaining)
}

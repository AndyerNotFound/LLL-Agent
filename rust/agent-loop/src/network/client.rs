use super::config::ModuleConfig;
use super::runtime::{worker_stopped, Budget, NetworkRuntime};
use super::stream::OpenResponse;
use super::{
    policy, retry, upload, ModuleKind, NetworkConfig, NetworkError, NetworkErrorKind,
    NetworkRequest, NetworkResponse, NetworkStreamResponse, ProxyRoute,
};
use crate::tool::CancellationToken;
use reqwest::{header::HeaderMap, Client, StatusCode};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::OwnedSemaphorePermit;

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
    runtime: Arc<NetworkRuntime>,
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
        let runtime = Arc::new(NetworkRuntime::new(&config.io)?);
        Ok(Self {
            inner: Arc::new(NetworkInner {
                config,
                security,
                modules,
                runtime,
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

    /// Collect a whole HTTP response. Body failures can be retried here if the
    /// module policy authorizes replay, since no response bytes have escaped.
    pub fn execute(
        &self,
        request: NetworkRequest,
        cancellation: &CancellationToken,
    ) -> Result<NetworkResponse, NetworkError> {
        let outcome = self.submit(request, cancellation, ResponseMode::Buffered)?;
        match outcome.response {
            ExchangeResponse::Buffered(response) => Ok(response),
            ExchangeResponse::Stream(_) => unreachable!("buffered response requested"),
        }
    }

    /// Open a response at the headers. Only failures before the response is
    /// handed to the caller are eligible for network retries.
    pub fn open_stream(
        &self,
        request: NetworkRequest,
        cancellation: &CancellationToken,
    ) -> Result<NetworkStreamResponse, NetworkError> {
        let outcome = self.submit(request, cancellation, ResponseMode::Stream)?;
        match outcome.response {
            ExchangeResponse::Stream(response) => Ok(NetworkStreamResponse::new(
                response,
                outcome.attempts,
                self.network.inner.runtime.clone(),
                outcome.budget,
                outcome.permit,
            )),
            ExchangeResponse::Buffered(_) => unreachable!("streaming response requested"),
        }
    }

    /// Open a long-lived SSE response using a finite host-configured lifetime.
    /// Only text/event-stream responses receive event semantics. The consumer
    /// must bound individual events; this handle cannot be collected wholesale.
    /// Destination, proxy, TLS, idle, cancellation and admission policies remain.
    pub fn open_event_stream(
        &self,
        mut request: NetworkRequest,
        cancellation: &CancellationToken,
    ) -> Result<NetworkStreamResponse, NetworkError> {
        request.event_stream = true;
        self.open_stream(request, cancellation)
    }

    fn submit(
        &self,
        request: NetworkRequest,
        cancellation: &CancellationToken,
        mode: ResponseMode,
    ) -> Result<ExchangeOutcome, NetworkError> {
        policy::validate_request(&request)?;
        let network = self.network.inner.clone();
        let module = self.state.clone();
        let budget = Arc::new(if request.event_stream {
            Budget::with_duration(
                Duration::from_millis(network.config.io.event_stream_lifetime_millis),
                cancellation.clone(),
            )
        } else {
            Budget::new(&network.config.limits, cancellation.clone())
        });
        budget.check()?;
        policy::validate_destination(
            &request.url,
            &network.config,
            network.security.is_enabled(),
            &module.route,
        )?;
        if request.body.len() > network.config.limits.max_request_bytes {
            return Err(upload::too_large());
        }
        self.network.inner.runtime.run(async move {
            let permit = budget
                .wait(network.runtime.requests.clone().acquire_owned())
                .await?
                .map_err(|_| worker_stopped())?;
            let (response, attempts) = exchange(&network, &module, &request, &budget, mode).await?;
            Ok(ExchangeOutcome {
                response,
                attempts,
                budget,
                permit,
            })
        })
    }
}

#[derive(Clone, Copy)]
enum ResponseMode {
    Buffered,
    Stream,
}

enum ExchangeResponse {
    Buffered(NetworkResponse),
    Stream(OpenResponse),
}

impl ExchangeResponse {
    fn metadata(&self) -> (StatusCode, &HeaderMap) {
        match self {
            Self::Buffered(response) => (response.status, &response.headers),
            Self::Stream(response) => (response.status, &response.headers),
        }
    }
}

struct ExchangeOutcome {
    response: ExchangeResponse,
    attempts: usize,
    budget: Arc<Budget>,
    permit: OwnedSemaphorePermit,
}

async fn exchange(
    network: &NetworkInner,
    module: &ModuleState,
    request: &NetworkRequest,
    budget: &Budget,
    mode: ResponseMode,
) -> Result<(ExchangeResponse, usize), NetworkError> {
    let kind = module.config.kind;
    let policy = &module.config.retry;
    let max_retries = if kind == ModuleKind::Tool {
        0
    } else {
        policy.max_retries
    };
    let mut attempts = 0;
    loop {
        budget
            .check()
            .map_err(|error| error.with_attempts(attempts))?;
        attempts += 1;
        let result = match super::exchange::send_once(
            module,
            &network.config,
            &network.security,
            request,
            &network.runtime.upload_workers,
            budget,
        )
        .await
        {
            Ok(response) => match mode {
                ResponseMode::Buffered => response
                    .collect(budget, attempts)
                    .await
                    .map(ExchangeResponse::Buffered),
                ResponseMode::Stream => Ok(ExchangeResponse::Stream(response)),
            },
            Err(error) => Err(error),
        };
        let result = result.map_err(|error| error.with_attempts(attempts));
        let can_retry = match &result {
            Ok(response) => {
                retry::retry_status(kind, policy, request, response.metadata().0.as_u16())
            }
            Err(error) => retry::retry_error(kind, policy, request, error),
        };
        if !can_retry || attempts > max_retries {
            return result.map(|response| (response, attempts));
        }
        let headers = result.as_ref().ok().map(|response| response.metadata().1);
        let delay = retry::delay(policy, attempts - 1, headers, SystemTime::now());
        let remaining = budget
            .check()
            .map_err(|error| error.with_attempts(attempts))?;
        if delay >= remaining {
            return result.map(|response| (response, attempts));
        }
        drop(result);
        budget
            .wait(tokio::time::sleep(delay))
            .await
            .map_err(|error| error.with_attempts(attempts))?;
    }
}

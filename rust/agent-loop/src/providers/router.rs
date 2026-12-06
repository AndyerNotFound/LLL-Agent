use super::codecs::{self, RequestOptions, StreamDecoder};
use super::config::{module_id, RouteConfig, SelectionStrategy};
use super::credentials::{self, Credential};
use super::{ProviderError, ProvidersConfig};
use crate::config::AgentConfig;
use crate::model::{
    Message, ModelClient, ModelCompletion, ModelContext, ModelEvent, ModelFailure,
    ModelFailureKind, Reply,
};
use crate::network::{header::HeaderMap, NetworkError, NetworkErrorKind};
use crate::tool_detail::ToolDetail;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// Foreground text sink: display-only deltas, host I/O errors are fatal.
type DeltaSink<'a> = dyn FnMut(&str) -> std::io::Result<()> + 'a;

/// Immutable provider/credential snapshot plus shared in-process health state.
/// Only route-listed candidates can receive data. There is no implicit provider
/// discovery, cross-provider fallback, background probe or environment proxy.
pub struct ProviderRouter {
    settings: ProvidersConfig,
    credentials: Vec<Vec<Option<Credential>>>,
    state: Mutex<RouterState>,
}

#[derive(Default)]
struct KeyHealth {
    rejected: bool,
    cooldown_until: Option<Instant>,
    in_flight: usize,
}

struct RouterState {
    keys: Vec<Vec<KeyHealth>>,
    groups: BTreeMap<String, Instant>,
    cursors: BTreeMap<String, usize>,
    /// Credential slot pinned to one conversation's prefix epoch. A slot is a
    /// cache domain, protocol, model and detail policy, because a provider cache is
    /// keyed by all four. Entries are replaced on the next epoch or after a failure.
    pins: BTreeMap<(String, u64), Slot>,
}

/// One provider cache namespace: credentials that share an account-level cache,
/// speaking one protocol, serving one model. Rotating inside a slot is free;
/// leaving it pays a cold prefill.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Slot {
    domain: String,
    protocol: super::Protocol,
    model: String,
    /// The body reduction policy is part of the prefix: a provider that withholds
    /// successful tool output sees different bytes for the same transcript.
    detail: ToolDetail,
}

#[derive(Clone, Copy)]
struct Candidate {
    target: usize,
    provider: usize,
    key: usize,
    priority: i32,
    weight: u64,
}

/// Never keep the state lock while doing I/O or invoking a host callback.
struct Reservation<'a> {
    router: &'a ProviderRouter,
    candidate: Candidate,
    /// True when this reservation came from the conversation's warm pin rather
    /// than a fresh strategy choice. Only a pinned attempt may wait out a 429.
    pinned: bool,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut state = self
            .router
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let health = &mut state.keys[self.candidate.provider][self.candidate.key];
        health.in_flight = health.in_flight.saturating_sub(1);
    }
}

impl std::fmt::Debug for ProviderRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderRouter")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl ProviderRouter {
    pub fn new(settings: ProvidersConfig, base_dir: &Path) -> Result<Self, ProviderError> {
        settings.validate()?;
        let mut resolved = Vec::new();
        let mut health = Vec::new();
        for provider in &settings.providers {
            let mut keys = Vec::new();
            let mut states = Vec::new();
            for key in &provider.keys {
                // Disabled future credentials do not require their environment
                // variables to exist. Every enabled credential fails closed.
                keys.push(if key.enabled {
                    Some(credentials::resolve(&key.secret, base_dir)?)
                } else {
                    None
                });
                states.push(KeyHealth::default());
            }
            resolved.push(keys);
            health.push(states);
        }
        Ok(Self {
            settings,
            credentials: resolved,
            state: Mutex::new(RouterState {
                keys: health,
                groups: BTreeMap::new(),
                cursors: BTreeMap::new(),
                pins: BTreeMap::new(),
            }),
        })
    }

    /// Call before constructing AgentRuntime. Network identities cannot be
    /// added to an already initialized runtime. Set AgentConfig.model to a route
    /// name (usually settings().default_route), not an upstream model name.
    pub fn apply_network(&self, config: &mut AgentConfig) -> Result<(), ProviderError> {
        config.network = self.settings.network_config()?;
        // Compaction thresholds travel with the document that names the models, so a host
        // never has to repeat them in AgentConfig.
        config.compaction = self.settings.compaction.clone();
        Ok(())
    }

    pub fn settings(&self) -> &ProvidersConfig {
        &self.settings
    }

    pub fn health(&self) -> Result<Value, ProviderError> {
        let state = self
            .state
            .lock()
            .map_err(|_| ProviderError::new("provider router state is unavailable"))?;
        let now = Instant::now();
        let providers: Vec<Value> = self.settings.providers.iter().enumerate().map(|(p, provider)| {
            let keys: Vec<Value> = provider.keys.iter().enumerate().map(|(k, key)| {
                let health = &state.keys[p][k];
                let group_until = key.rate_limit_group.as_ref().and_then(|g| state.groups.get(g)).copied();
                let until = health.cooldown_until.into_iter().chain(group_until).max();
                json!({"id":key.id,"enabled":key.enabled,"credential_rejected":health.rejected,
                    "in_flight":health.in_flight,"cooldown_millis":until.map(|at| u64::try_from(at.saturating_duration_since(now).as_millis()).unwrap_or(u64::MAX)).unwrap_or(0)})
            }).collect();
            json!({"id":provider.id,"keys":keys})
        }).collect();
        Ok(json!({"providers":providers}))
    }

    /// Pick one credential for this attempt.
    ///
    /// A pinned slot wins while it still has an eligible key: the point is to keep
    /// the provider's prefix cache warm for the duration of one epoch. Only a
    /// failure, a cooldown, capacity pressure or a new epoch moves it.
    fn reserve<'a>(
        &'a self,
        name: &str,
        route: &RouteConfig,
        tried: &BTreeSet<(usize, usize)>,
        pin: Option<(&str, u64)>,
    ) -> Result<Option<Reservation<'a>>, ModelFailure> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| fatal("provider router state is unavailable"))?;
        let now = Instant::now();
        let mut candidates = Vec::new();
        for (target_index, target) in route.candidates.iter().enumerate() {
            let p = self
                .settings
                .providers
                .iter()
                .position(|provider| provider.id == target.provider)
                .ok_or_else(|| fatal("route references an unknown provider"))?;
            for (k, key) in self.settings.providers[p].keys.iter().enumerate() {
                let candidate = Candidate {
                    target: target_index,
                    provider: p,
                    key: k,
                    priority: target.priority,
                    weight: u64::from(key.weight),
                };
                if self.eligible(&state, route, candidate, tried, now) {
                    candidates.push(candidate);
                }
            }
        }
        if let Some((pin_key, epoch)) = pin {
            let pin_key = (pin_key.to_owned(), epoch);
            if let Some(slot) = state.pins.get(&pin_key).cloned() {
                let mut pinned: Vec<Candidate> = candidates
                    .iter()
                    .copied()
                    .filter(|candidate| self.in_slot(route, &slot, *candidate))
                    .collect();
                if let Some(priority) = pinned.iter().map(|candidate| candidate.priority).max() {
                    pinned.retain(|candidate| candidate.priority == priority);
                    let candidate = *pinned
                        .iter()
                        .min_by_key(|candidate| {
                            state.keys[candidate.provider][candidate.key].in_flight
                        })
                        .unwrap_or(&pinned[0]);
                    state.keys[candidate.provider][candidate.key].in_flight += 1;
                    return Ok(Some(Reservation {
                        router: self,
                        candidate,
                        pinned: true,
                    }));
                }
                state.pins.remove(&pin_key);
            }
        }
        let Some(priority) = candidates.iter().map(|candidate| candidate.priority).max() else {
            return Ok(None);
        };
        candidates.retain(|candidate| candidate.priority == priority);
        let index = match route.strategy {
            SelectionStrategy::Ordered => 0,
            SelectionStrategy::RoundRobin => {
                let cursor = state.cursors.entry(name.to_owned()).or_default();
                let index = *cursor % candidates.len();
                *cursor = cursor.wrapping_add(1);
                index
            }
            SelectionStrategy::Weighted => {
                // Target weights must not silently grow with the number of
                // credentials a provider owns. Select target, then key.
                let targets: BTreeMap<usize, u64> = candidates
                    .iter()
                    .map(|candidate| {
                        (
                            candidate.target,
                            u64::from(route.candidates[candidate.target].weight),
                        )
                    })
                    .collect();
                let targets: Vec<(usize, u64)> = targets.into_iter().collect();
                let target = choose_weighted(&targets);
                let keys: Vec<(usize, u64)> = candidates
                    .iter()
                    .enumerate()
                    .filter(|(_, candidate)| candidate.target == target)
                    .map(|(index, candidate)| (index, candidate.weight))
                    .collect();
                choose_weighted(&keys)
            }
        };
        let candidate = candidates[index];
        if let Some((pin_key, epoch)) = pin {
            // Bounded: a host may run many short conversations through one router.
            // Clearing costs at most one cold prefill per live conversation.
            if state.pins.len() >= 256 {
                state.pins.clear();
            }
            state
                .pins
                .insert((pin_key.to_owned(), epoch), self.slot_of(route, candidate));
        }
        state.keys[candidate.provider][candidate.key].in_flight += 1;
        Ok(Some(Reservation {
            router: self,
            candidate,
            pinned: false,
        }))
    }

    /// Health and route-filter test shared by pinning and fresh selection.
    fn eligible(
        &self,
        state: &RouterState,
        route: &RouteConfig,
        candidate: Candidate,
        tried: &BTreeSet<(usize, usize)>,
        now: Instant,
    ) -> bool {
        let target = &route.candidates[candidate.target];
        let provider = &self.settings.providers[candidate.provider];
        let key = &provider.keys[candidate.key];
        let health = &state.keys[candidate.provider][candidate.key];
        let group_cooling = key
            .rate_limit_group
            .as_ref()
            .and_then(|group| state.groups.get(group))
            .is_some_and(|until| *until > now);
        key.enabled
            && !health.rejected
            && !tried.contains(&(candidate.target, candidate.key))
            && self.credentials[candidate.provider][candidate.key].is_some()
            && (target.keys.is_empty() || target.keys.contains(&key.id))
            && health.in_flight < key.max_in_flight
            && !health.cooldown_until.is_some_and(|until| until > now)
            && !group_cooling
    }

    fn slot_of(&self, route: &RouteConfig, candidate: Candidate) -> Slot {
        let provider = &self.settings.providers[candidate.provider];
        Slot {
            domain: provider
                .cache_domain
                .clone()
                .unwrap_or_else(|| provider.id.clone()),
            protocol: provider.protocol,
            model: route.candidates[candidate.target].model.clone(),
            detail: provider.tool_detail(),
        }
    }

    fn in_slot(&self, route: &RouteConfig, slot: &Slot, candidate: Candidate) -> bool {
        let provider = &self.settings.providers[candidate.provider];
        let domain = provider.cache_domain.as_deref().unwrap_or(&provider.id);
        domain == slot.domain.as_str()
            && provider.protocol == slot.protocol
            && provider.tool_detail() == slot.detail
            && route.candidates[candidate.target].model.as_str() == slot.model.as_str()
    }

    fn reject_key(&self, candidate: Candidate) -> Result<(), ModelFailure> {
        self.state
            .lock()
            .map_err(|_| fatal("provider router state is unavailable"))?
            .keys[candidate.provider][candidate.key]
            .rejected = true;
        Ok(())
    }

    fn cool_key(
        &self,
        candidate: Candidate,
        route: &RouteConfig,
        headers: &HeaderMap,
    ) -> Result<Duration, ModelFailure> {
        let configured = Duration::from_millis(route.cooldown_millis);
        let delay = retry_after(headers).map_or(configured, |delay| delay.max(configured));
        let mut state = self
            .state
            .lock()
            .map_err(|_| fatal("provider router state is unavailable"))?;
        let until = Instant::now().checked_add(delay);
        let health = &mut state.keys[candidate.provider][candidate.key];
        if let Some(until) = until {
            health.cooldown_until = Some(health.cooldown_until.map_or(until, |old| old.max(until)));
        } else {
            // An unrepresentable Retry-After must not become immediate retry.
            health.rejected = true;
        }
        if let (Some(group), Some(until)) = (
            &self.settings.providers[candidate.provider].keys[candidate.key].rate_limit_group,
            until,
        ) {
            state
                .groups
                .entry(group.clone())
                .and_modify(|old| *old = (*old).max(until))
                .or_insert(until);
        }
        Ok(delay)
    }

    fn run(
        &self,
        messages: &[Message],
        tools: &[Value],
        config: &AgentConfig,
        context: &ModelContext<'_>,
        mut sink: Option<&mut DeltaSink<'_>>,
    ) -> Result<ModelCompletion, ModelFailure> {
        let route = self
            .settings
            .routes
            .get(&config.model)
            .ok_or_else(|| fatal("unknown model route"))?;
        let network = context
            .network
            .ok_or_else(|| fatal("provider router requires the host-owned network context"))?;
        let budget = context.cancellation.with_timeout(Duration::from_millis(
            route
                .total_timeout_millis
                .min(config.network.limits.total_timeout_millis),
        ));
        let streaming = sink.is_some();
        let mut tried = BTreeSet::new();
        let mut attempts = 0_usize;
        let mut last_failure = None;
        // A pin is advisory: adapters without a router never set it.
        let pin = context.cache.as_ref().map(|cache| (cache.key, cache.epoch));
        for _ in 0..route.max_attempts {
            if budget.is_cancelled() {
                return Err(fatal("provider operation cancelled or deadline exceeded")
                    .with_retries(attempts.saturating_sub(1)));
            }
            let reservation = self
                .reserve(&config.model, route, &tried, pin)
                .map_err(|error| error.with_retries(attempts.saturating_sub(1)))?;
            let Some(reservation) = reservation else {
                break;
            };
            let candidate = reservation.candidate;
            let pinned = reservation.pinned;
            tried.insert((candidate.target, candidate.key));
            let provider = &self.settings.providers[candidate.provider];
            let target = &route.candidates[candidate.target];
            let credential = self.credentials[candidate.provider][candidate.key]
                .as_ref()
                .ok_or_else(|| fatal("selected credential is unavailable"))?;
            // Reduction happens per attempt, for the provider that is actually about
            // to receive the body. Failover to a stricter provider therefore cannot
            // inherit details already offered to a more permissive one.
            let detail = provider.tool_detail();
            let request_messages = crate::tool_detail::sanitize_messages(messages, detail);
            let request = codecs::build_request(
                &RequestOptions {
                    protocol: provider.protocol,
                    base_url: provider
                        .base_url
                        .as_deref()
                        .unwrap_or_else(|| provider.protocol.default_base_url()),
                    api_key: credential.expose(),
                    model: &target.model,
                    max_tokens: route.max_tokens,
                    api_version: provider.api_version.as_deref(),
                    headers: &provider.headers,
                    stream: streaming,
                },
                &request_messages,
                tools,
            )
            .map_err(|error| error.with_retries(attempts.saturating_sub(1)))?;
            let module = network
                .agent_module(&module_id(candidate.provider, candidate.key))
                .map_err(|_| {
                    fatal("provider network identity is missing or has the wrong caller class")
                })?;
            let sent = if streaming {
                module
                    .open_stream(request, &budget)
                    .map(|stream| Sent::Stream(Box::new(stream)))
            } else {
                module.execute(request, &budget).map(Sent::Buffered)
            };
            let sent = match sent {
                Ok(sent) => sent,
                Err(error) => {
                    attempts = attempts.saturating_add(error.attempts);
                    let safe_unsent = error.request_was_not_sent()
                        && matches!(error.kind, NetworkErrorKind::Connect);
                    let failure = network_failure(&error).with_retries(attempts.saturating_sub(1));
                    if !safe_unsent {
                        return Err(failure);
                    }
                    last_failure = Some(failure);
                    continue;
                }
            };
            match sent {
                Sent::Buffered(response) => {
                    attempts = attempts.saturating_add(response.attempts);
                    let retries = attempts.saturating_sub(1);
                    if response.status.is_success() {
                        let reply = codecs::parse_response(provider.protocol, &response.body)
                            .map_err(|error| error.with_retries(retries))?;
                        return Ok(ModelCompletion::new(reply, retries)
                            .with_model(target.model.as_str())
                            .with_tool_detail(detail));
                    }
                    let wait = self.handle_status(
                        candidate,
                        route,
                        response.status,
                        &response.headers,
                        &response.body,
                        retries,
                        &mut last_failure,
                    )?;
                    Self::wait_for_cached_key(
                        route, &budget, &mut tried, candidate, pinned, wait,
                    );
                }
                Sent::Stream(mut stream) => {
                    attempts = attempts.saturating_add(stream.attempts);
                    let retries = attempts.saturating_sub(1);
                    if !stream.status.is_success() {
                        let buffered = stream.collect().map_err(|error| {
                            network_failure(&error).with_retries(attempts.saturating_sub(1))
                        })?;
                        let wait = self.handle_status(
                            candidate,
                            route,
                            buffered.status,
                            &buffered.headers,
                            &buffered.body,
                            retries,
                            &mut last_failure,
                        )?;
                        Self::wait_for_cached_key(
                            route, &budget, &mut tried, candidate, pinned, wait,
                        );
                        continue;
                    }
                    if has_json_content_type(&stream.headers) {
                        // Some compatible servers ignore `stream: true` and answer
                        // with one JSON document. Parse it instead of feeding the
                        // body to the SSE decoder, and paint its text once because
                        // the caller asked for deltas.
                        let buffered = stream.collect().map_err(|error| {
                            network_failure(&error).with_retries(attempts.saturating_sub(1))
                        })?;
                        let reply = codecs::parse_response(provider.protocol, &buffered.body)
                            .map_err(|error| error.with_retries(retries))?;
                        if let Some(callback) = sink.as_mut() {
                            if let Some(text) = reply.message.content.as_deref() {
                                if !text.is_empty() && callback(text).is_err() {
                                    return Err(ModelFailure::delta_sink());
                                }
                            }
                        }
                        return Ok(ModelCompletion::new(reply, retries)
                            .with_model(target.model.as_str())
                            .with_tool_detail(detail));
                    }
                    let mut decoder = StreamDecoder::new(provider.protocol);
                    let mut delivered_bytes = false;
                    let mut sink_failed = false;
                    let mut decode_failure = None;
                    {
                        let mut emit = |event: ModelEvent| {
                            if let ModelEvent::TextDelta(text) = event {
                                if !sink_failed {
                                    if let Some(callback) = sink.as_mut() {
                                        if callback(&text).is_err() {
                                            sink_failed = true;
                                        }
                                    }
                                }
                            }
                        };
                        loop {
                            match stream.next_chunk() {
                                Ok(Some(chunk)) => {
                                    delivered_bytes = true;
                                    if let Err(error) = decoder.push(&chunk, &mut emit) {
                                        decode_failure = Some(error);
                                        break;
                                    }
                                }
                                Ok(None) => break,
                                Err(error) => {
                                    let mut failure = network_failure(&error)
                                        .with_retries(attempts.saturating_sub(1));
                                    if delivered_bytes {
                                        failure.kind = ModelFailureKind::Fatal;
                                    }
                                    return Err(failure);
                                }
                            }
                        }
                        if let Some(error) = decode_failure {
                            return Err(error.with_retries(retries));
                        }
                        let reply = decoder.finish_with_sink(&mut emit);
                        drop(emit);
                        if sink_failed {
                            return Err(ModelFailure::delta_sink());
                        }
                        let reply = reply.map_err(|error| error.with_retries(retries))?;
                        return Ok(ModelCompletion::new(reply, retries)
                            .with_model(target.model.as_str())
                            .with_tool_detail(detail));
                    }
                }
            }
            // reservation drops here before selecting the next credential.
        }
        Err(last_failure.unwrap_or_else(|| {
            fatal("no eligible provider keys (disabled, cooling down, busy or not in route)")
        }))
    }

    /// Prefer waiting out the pinned key's cooldown over paying a cold prefill.
    ///
    /// The wait is bounded by the route's `warm_wait_millis` and by the operation's
    /// cancellation token. On success the candidate is removed from `tried`, so the
    /// next reservation may select it again now that its cooldown has elapsed.
    fn wait_for_cached_key(
        route: &RouteConfig,
        budget: &crate::tool::CancellationToken,
        tried: &mut BTreeSet<(usize, usize)>,
        candidate: Candidate,
        pinned: bool,
        delay: Option<Duration>,
    ) {
        // A fresh strategy choice has no warm prefix to protect; failing over
        // immediately is cheaper than waiting for a key that never served it.
        if !pinned {
            return;
        }
        let Some(delay) = delay else {
            return;
        };
        if route.warm_wait_millis == 0 {
            return;
        }
        let Some(wait) = delay.checked_add(Duration::from_millis(50)) else {
            return;
        };
        if wait > Duration::from_millis(route.warm_wait_millis) {
            return;
        }
        let Some(deadline) = Instant::now().checked_add(wait) else {
            return;
        };
        while !budget.is_cancelled() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                tried.remove(&(candidate.target, candidate.key));
                return;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(20)));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_status(
        &self,
        candidate: Candidate,
        route: &RouteConfig,
        status: crate::network::StatusCode,
        headers: &HeaderMap,
        body: &[u8],
        retries: usize,
        last_failure: &mut Option<ModelFailure>,
    ) -> Result<Option<Duration>, ModelFailure> {
        match status.as_u16() {
            401 => {
                self.reject_key(candidate)
                    .map_err(|error| error.with_retries(retries))?;
                *last_failure =
                    Some(fatal("upstream rejected a credential (HTTP 401)").with_retries(retries));
                Ok(None)
            }
            429 => {
                let delay = self
                    .cool_key(candidate, route, headers)
                    .map_err(|error| error.with_retries(retries))?;
                *last_failure = Some(
                    ModelFailure::new(
                        ModelFailureKind::RateLimit,
                        "upstream rate limit (HTTP 429)",
                    )
                    .with_retries(retries),
                );
                Ok(Some(delay))
            }
            status => {
                // A missing answer/500/timeout does not prove the POST was
                // unexecuted. Never fail over an ambiguous send.
                let kind = if context_overflow(body) {
                    ModelFailureKind::ContextOverflow
                } else if status >= 500 {
                    ModelFailureKind::Transient
                } else {
                    ModelFailureKind::Fatal
                };
                Err(ModelFailure::new(
                    kind,
                    format!("upstream request failed (HTTP {status})"),
                )
                .with_retries(retries))
            }
        }
    }
}

enum Sent {
    Buffered(crate::network::NetworkResponse),
    Stream(Box<crate::network::NetworkStreamResponse>),
}

impl ModelClient for ProviderRouter {
    fn available_routes(&self) -> Vec<String> {
        self.settings.routes.keys().cloned().collect()
    }

    fn manages_network_retries(&self) -> bool {
        true
    }

    fn complete_with_context(
        &self,
        messages: &[Message],
        tools: &[Value],
        config: &AgentConfig,
        context: &ModelContext<'_>,
    ) -> Result<ModelCompletion, ModelFailure> {
        self.run(messages, tools, config, context, None)
    }

    fn complete_with_deltas(
        &self,
        messages: &[Message],
        tools: &[Value],
        config: &AgentConfig,
        context: &ModelContext<'_>,
        on_delta: &mut dyn FnMut(&str) -> std::io::Result<()>,
    ) -> Result<ModelCompletion, ModelFailure> {
        self.run(messages, tools, config, context, Some(on_delta))
    }

    fn complete(
        &self,
        _messages: &[Message],
        _tools: &[Value],
        _config: &AgentConfig,
    ) -> Result<Reply, ModelFailure> {
        Err(fatal(
            "provider router requires complete_with_context and a host-owned network",
        ))
    }
}

fn fatal(detail: &str) -> ModelFailure {
    ModelFailure::new(ModelFailureKind::Fatal, detail)
}

fn choose_weighted(choices: &[(usize, u64)]) -> usize {
    let total: u64 = choices.iter().map(|(_, weight)| *weight).sum();
    let mut draw = fastrand::u64(..total);
    for (index, weight) in choices {
        if draw < *weight {
            return *index;
        }
        draw -= *weight;
    }
    choices[0].0
}

fn network_failure(error: &NetworkError) -> ModelFailure {
    let kind = match error.kind {
        NetworkErrorKind::Connect
        | NetworkErrorKind::Timeout
        | NetworkErrorKind::Connection
        | NetworkErrorKind::ResponseBody => ModelFailureKind::Transient,
        _ => ModelFailureKind::Fatal,
    };
    // NetworkError's Display is redacted by contract; no upstream body is kept.
    ModelFailure::new(kind, error.to_string())
}

fn context_overflow(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    // Bind each pointer before iterating: an array of temporary borrows would not
    // outlive the iterator (E0597).
    let code = value.pointer("/error/code").and_then(Value::as_str);
    let kind = value.pointer("/error/type").and_then(Value::as_str);
    code.into_iter().chain(kind).any(|code| {
        matches!(
            code,
            "context_length_exceeded"
                | "context_window_exceeded"
                | "prompt_too_long"
                | "input_too_long"
        )
    })
}

fn has_json_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(crate::network::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_ascii_lowercase())
        .is_some_and(|mime| mime == "application/json" || mime.ends_with("+json"))
}

fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let text = headers.get("retry-after")?.to_str().ok()?.trim();
    if let Ok(seconds) = text.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    httpdate::parse_http_date(text)
        .ok()
        .map(|at| at.duration_since(SystemTime::now()).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_supports_seconds_and_http_dates() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", "120".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(120)));
        headers.insert(
            "retry-after",
            httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(120))
                .parse()
                .unwrap(),
        );
        let delay = retry_after(&headers).unwrap();
        assert!((118..=120).contains(&delay.as_secs()));
    }

    #[test]
    fn target_weight_is_independent_of_credential_count() {
        let keys: Vec<Value> = (0..10)
            .map(|index| json!({"id":format!("k{index}"),"secret":{"source":"none"}}))
            .collect();
        let settings: ProvidersConfig = serde_json::from_value(json!({"providers":[
            {"id":"small","protocol":"openai_chat","keys":[{"id":"k","secret":{"source":"none"}}]},
            {"id":"large","protocol":"openai_chat","keys":keys}],
            "routes":{"default":{"strategy":"weighted","candidates":[
                {"provider":"small","model":"m","weight":1},{"provider":"large","model":"m","weight":1}]}}})).unwrap();
        let router = ProviderRouter::new(settings, Path::new(".")).unwrap();
        let route = &router.settings.routes["default"];
        fastrand::seed(0x1234);
        let mut small = 0;
        for _ in 0..5000 {
            let reservation = router
                .reserve("default", route, &BTreeSet::new(), None)
                .unwrap()
                .unwrap();
            small += usize::from(reservation.candidate.provider == 0);
        }
        assert!(
            (2100..2900).contains(&small),
            "equal target weights produced {small}/5000 for the one-key provider"
        );
    }

    #[test]
    fn very_large_retry_after_remains_safe_to_inspect() {
        let settings: ProvidersConfig = serde_json::from_value(json!({"providers":[
            {"id":"p","protocol":"openai_chat","keys":[{"id":"k","secret":{"source":"none"}}]}],
            "routes":{"default":{"candidates":[{"provider":"p","model":"m"}]}}}))
        .unwrap();
        let router = ProviderRouter::new(settings, Path::new(".")).unwrap();
        let route = &router.settings.routes["default"];
        let reservation = router
            .reserve("default", route, &BTreeSet::new(), None)
            .unwrap()
            .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", u64::MAX.to_string().parse().unwrap());
        router
            .cool_key(reservation.candidate, route, &headers)
            .unwrap();
        assert!(router.health().is_ok());
    }

    #[test]
    fn only_explicit_context_error_codes_enable_compaction() {
        assert!(context_overflow(
            br#"{"error":{"code":"context_length_exceeded"}}"#
        ));
        assert!(!context_overflow(
            br#"{"error":{"message":"secret prompt mentions context_length_exceeded"}}"#
        ));
    }

    #[test]
    fn a_pin_holds_one_slot_until_the_epoch_changes() {
        let settings: ProvidersConfig = serde_json::from_value(json!({"providers":[
            {"id":"a","protocol":"openai_chat","keys":[{"id":"one","secret":{"source":"none"}}]},
            {"id":"b","protocol":"openai_chat","keys":[{"id":"two","secret":{"source":"none"}}]}],
            "routes":{"default":{"strategy":"round_robin","candidates":[
                {"provider":"a","model":"m"},{"provider":"b","model":"m"}]}}})).unwrap();
        let router = ProviderRouter::new(settings, Path::new(".")).unwrap();
        let route = &router.settings.routes["default"];
        let first = router
            .reserve("default", route, &BTreeSet::new(), Some(("s", 7)))
            .unwrap()
            .unwrap()
            .candidate;
        let again = router
            .reserve("default", route, &BTreeSet::new(), Some(("s", 7)))
            .unwrap()
            .unwrap()
            .candidate;
        assert_eq!(
            (again.provider, again.key),
            (first.provider, first.key),
            "the same epoch must not rotate away from its warm key"
        );
        let next = router
            .reserve("default", route, &BTreeSet::new(), Some(("s", 8)))
            .unwrap()
            .unwrap()
            .candidate;
        assert_ne!(
            (next.provider, next.key),
            (first.provider, first.key),
            "a new epoch is the only free moment to rebalance"
        );
    }

    #[test]
    fn keys_in_one_cache_domain_share_a_pin() {
        let settings: ProvidersConfig = serde_json::from_value(json!({"providers":[
            {"id":"a","protocol":"openai_chat","cache_domain":"org","keys":[
                {"id":"one","secret":{"source":"none"}},{"id":"two","secret":{"source":"none"}}]},
            {"id":"b","protocol":"openai_chat","cache_domain":"org","keys":[
                {"id":"three","secret":{"source":"none"}}]}],
            "routes":{"default":{"strategy":"ordered","candidates":[
                {"provider":"a","model":"m"},{"provider":"b","model":"m"}]}}})).unwrap();
        let router = ProviderRouter::new(settings, Path::new(".")).unwrap();
        let route = &router.settings.routes["default"];
        let first = router
            .reserve("default", route, &BTreeSet::new(), Some(("s", 1)))
            .unwrap()
            .unwrap()
            .candidate;
        assert_eq!((first.provider, first.key), (0, 0));
        // Saturate the pinned key. The sibling key in the same domain must serve
        // the request instead of paying a cold prefill on the other provider.
        router.state.lock().unwrap().keys[0][0].in_flight = 4;
        let second = router
            .reserve("default", route, &BTreeSet::new(), Some(("s", 1)))
            .unwrap()
            .unwrap()
            .candidate;
        assert_eq!((second.provider, second.key), (0, 1));
    }
}

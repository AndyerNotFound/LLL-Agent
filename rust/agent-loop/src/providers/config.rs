use super::protocol::Protocol;
use super::ProviderError;
use crate::network::{header, ModuleConfig, NetworkConfig, ProxyRoute, RetryPolicy, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProvidersConfig {
    pub version: u32,
    pub default_route: String,
    pub providers: Vec<ProviderConfig>,
    pub routes: BTreeMap<String, RouteConfig>,
    pub network: NetworkConfig,
    /// Per-model context compaction. Thresholds are keyed by upstream model name, or by
    /// route name for a route whose candidates share one model.
    pub compaction: crate::compaction::CompactionConfig,
}

impl Default for ProvidersConfig {
    fn default() -> Self {
        Self {
            version: 1,
            default_route: "default".into(),
            providers: Vec::new(),
            routes: BTreeMap::new(),
            network: NetworkConfig::default(),
            compaction: crate::compaction::CompactionConfig::default(),
        }
    }
}

// Configuration may contain inline credentials, proxy passwords and arbitrary
// custom headers. Debug must never depend on their Display implementations.
impl fmt::Debug for ProvidersConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProvidersConfig")
            .field("version", &self.version)
            .field("providers", &self.providers.len())
            .field("routes", &self.routes.len())
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    pub id: String,
    pub protocol: Protocol,
    /// Return complete tool arguments and successful tool output to the model and host.
    /// Existing provider documents omit this field and keep the historical full-detail behavior.
    #[serde(
        default = "tool_call_details_enabled",
        skip_serializing_if = "tool_call_details_omitted"
    )]
    pub return_tool_call_details: bool,
    /// Account-level prefix-cache namespace shared by credentials that hit the same
    /// upstream cache. Defaults to the provider id. Set the same value on two
    /// providers only when they are backed by the same account. A single provider
    /// entry must not mix accounts; split it into separate providers instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_domain: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_version: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Optional existing Agent-class network module used as a policy template
    /// (e.g. imported trust anchors). Credentials still get isolated identities.
    #[serde(default)]
    pub network_profile: Option<String>,
    #[serde(default)]
    pub proxy: Option<ProxyRoute>,
    pub keys: Vec<KeyConfig>,
}

impl ProviderConfig {
    /// The transport policy this provider applies to tool history.
    ///
    /// The router reduces the outgoing request for the provider that is about to
    /// serve it, so failover between providers with different settings cannot leak
    /// details to the stricter one.
    pub fn tool_detail(&self) -> crate::tool_detail::ToolDetail {
        if self.return_tool_call_details {
            crate::tool_detail::ToolDetail::Full
        } else {
            crate::tool_detail::ToolDetail::ErrorsOnly
        }
    }
}

impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("protocol", &self.protocol)
            .field("return_tool_call_details", &self.return_tool_call_details)
            .field("keys", &self.keys.len())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyConfig {
    pub id: String,
    pub secret: SecretSource,
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(default = "weight")]
    pub weight: u32,
    #[serde(default = "parallelism")]
    pub max_in_flight: usize,
    #[serde(default)]
    pub proxy: Option<ProxyRoute>,
    #[serde(default)]
    pub rate_limit_group: Option<String>,
}

impl fmt::Debug for KeyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyConfig")
            .field("enabled", &self.enabled)
            .field("max_in_flight", &self.max_in_flight)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum SecretSource {
    Env {
        name: String,
    },
    File {
        path: PathBuf,
    },
    Inline {
        value: String,
    },
    /// Explicit opt-in for a trusted local or otherwise unauthenticated service.
    None,
}

impl fmt::Debug for SecretSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretSource(<redacted>)")
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SelectionStrategy {
    #[default]
    Ordered,
    RoundRobin,
    Weighted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RouteConfig {
    pub strategy: SelectionStrategy,
    /// Total HTTP attempts across all candidates, including the initial send.
    pub max_attempts: usize,
    pub total_timeout_millis: u64,
    pub cooldown_millis: u64,
    /// How long a 429 may be waited out to keep the pinned prefix cache warm.
    /// Zero disables waiting and fails over immediately.
    #[serde(
        default = "warm_wait_default",
        skip_serializing_if = "warm_wait_omitted"
    )]
    pub warm_wait_millis: u64,
    pub max_tokens: u32,
    pub candidates: Vec<RouteTarget>,
}

impl Default for RouteConfig {
    fn default() -> Self {
        Self {
            strategy: SelectionStrategy::Ordered,
            max_attempts: 3,
            total_timeout_millis: 180_000,
            cooldown_millis: 30_000,
            warm_wait_millis: 35_000,
            max_tokens: 1024,
            candidates: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteTarget {
    pub provider: String,
    pub model: String,
    /// Empty selects every enabled credential from this provider.
    #[serde(default)]
    pub keys: Vec<String>,
    /// Higher priorities are exhausted before a lower priority is considered.
    #[serde(default)]
    pub priority: i32,
    #[serde(default = "weight")]
    pub weight: u32,
}

fn enabled() -> bool {
    true
}
fn tool_call_details_enabled() -> bool {
    true
}
fn tool_call_details_omitted(enabled: &bool) -> bool {
    *enabled
}
fn weight() -> u32 {
    1
}
fn parallelism() -> usize {
    4
}
fn warm_wait_default() -> u64 {
    // Must cover the default cooldown (30s) plus the settle margin, or the wait
    // would always be rejected and silently degrade to immediate failover.
    35_000
}
fn warm_wait_omitted(value: &u64) -> bool {
    *value == warm_wait_default()
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub(crate) fn module_id(provider: usize, key: usize) -> String {
    format!("provider.{provider}.{key}")
}

pub(crate) fn allowed_header(name: &str) -> bool {
    !super::codecs::is_reserved_header(name)
}

impl ProvidersConfig {
    /// Pure validation: never reads environment variables, secrets or the network.
    pub fn validate(&self) -> Result<(), ProviderError> {
        let bad = |message: &str| ProviderError::new(message);
        if self.version != 1 {
            return Err(bad("unsupported provider configuration version"));
        }
        if !valid_id(&self.default_route) || !self.routes.contains_key(&self.default_route) {
            return Err(bad("default_route must reference a configured route"));
        }
        if self.providers.is_empty() || self.providers.len() > 64 || self.routes.len() > 256 {
            return Err(bad(
                "provider or route count is outside the supported limits",
            ));
        }
        let mut provider_ids = BTreeSet::new();
        let mut key_count = 0_usize;
        for provider in &self.providers {
            if !valid_id(&provider.id) || !provider_ids.insert(&provider.id) {
                return Err(bad("provider IDs must be unique valid identifiers"));
            }
            let base = provider
                .base_url
                .as_deref()
                .unwrap_or_else(|| provider.protocol.default_base_url());
            let url = Url::parse(base).map_err(|_| bad("invalid provider base_url"))?;
            if !matches!(url.scheme(), "http" | "https")
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
                || base.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(bad(
                    "base_url must be an HTTP(S) API root without credentials, query or fragment",
                ));
            }
            if let Some(version) = &provider.api_version {
                if version.is_empty()
                    || version.len() > 64
                    || header::HeaderValue::from_str(version).is_err()
                {
                    return Err(bad("invalid provider api_version"));
                }
            }
            if let Some(domain) = &provider.cache_domain {
                if domain.is_empty()
                    || domain.len() > 128
                    || domain.chars().any(|c| c.is_control() || c.is_whitespace())
                {
                    return Err(bad("invalid provider cache_domain"));
                }
            }
            if provider.headers.len() > 32 {
                return Err(bad("too many custom provider headers"));
            }
            for (name, value) in &provider.headers {
                if !allowed_header(name)
                    || value.len() > 8192
                    || header::HeaderName::from_bytes(name.as_bytes()).is_err()
                    || header::HeaderValue::from_str(value).is_err()
                {
                    return Err(bad("invalid or reserved custom provider header"));
                }
            }
            if provider.keys.is_empty() || provider.keys.len() > 256 {
                return Err(bad(
                    "each provider requires between 1 and 256 explicit key entries",
                ));
            }
            key_count = key_count.saturating_add(provider.keys.len());
            let mut key_ids = BTreeSet::new();
            for key in &provider.keys {
                if !valid_id(&key.id) || !key_ids.insert(&key.id) {
                    return Err(bad("key IDs must be unique within a provider"));
                }
                if key.weight == 0
                    || key.weight > 1_000_000
                    || key.max_in_flight == 0
                    || key.max_in_flight > 1024
                {
                    return Err(bad("invalid key weight or concurrency limit"));
                }
                if key
                    .rate_limit_group
                    .as_deref()
                    .is_some_and(|id| !valid_id(id))
                {
                    return Err(bad("invalid key rate_limit_group"));
                }
                match &key.secret {
                    SecretSource::Env { name } => {
                        if name.is_empty()
                            || name.len() > 256
                            || !name.bytes().enumerate().all(|(i, b)| {
                                b == b'_'
                                    || b.is_ascii_alphabetic()
                                    || (i > 0 && b.is_ascii_digit())
                            })
                        {
                            return Err(bad("invalid credential environment-variable name"));
                        }
                    }
                    SecretSource::File { path } if path.as_os_str().is_empty() => {
                        return Err(bad("credential file path is empty"));
                    }
                    SecretSource::Inline { value } => {
                        super::credentials::validate_secret(value)?;
                    }
                    _ => {}
                }
            }
        }
        if key_count > 512 {
            return Err(bad("too many configured credentials"));
        }
        for (id, route) in &self.routes {
            if !valid_id(id) || route.candidates.is_empty() || route.candidates.len() > 256 {
                return Err(bad("invalid route identifier or candidate count"));
            }
            if !(1..=101).contains(&route.max_attempts)
                || !(1..=3_600_000).contains(&route.total_timeout_millis)
                || route.cooldown_millis > 3_600_000
                || route.warm_wait_millis > 600_000
                || !(1..=1_048_576).contains(&route.max_tokens)
            {
                return Err(bad(
                    "route attempt, timeout, cooldown, warm wait or token limit is outside supported bounds",
                ));
            }
            let mut targets = BTreeSet::new();
            for target in &route.candidates {
                let provider = self
                    .providers
                    .iter()
                    .find(|p| p.id == target.provider)
                    .ok_or_else(|| bad("route references an unknown provider"))?;
                if target.model.is_empty()
                    || target.model.len() > 512
                    || target
                        .model
                        .chars()
                        .any(|c| c.is_control() || c.is_whitespace())
                    || target.weight == 0
                    || target.weight > 1_000_000
                {
                    return Err(bad("invalid route model or weight"));
                }
                let mut keys = BTreeSet::new();
                for key in &target.keys {
                    if !keys.insert(key) || !provider.keys.iter().any(|entry| &entry.id == key) {
                        return Err(bad("route references an unknown or duplicate key"));
                    }
                }
                // Identical target entries would unintentionally multiply weights.
                if !targets.insert((
                    target.provider.clone(),
                    target.model.clone(),
                    target.keys.clone(),
                )) {
                    return Err(bad("duplicate route target"));
                }
            }
        }
        self.network_config()?
            .validate()
            .map_err(|_| bad("invalid provider network configuration"))?;
        self.compaction
            .validate()
            .map_err(|_| bad("invalid provider compaction configuration"))?;
        Ok(())
    }

    pub(crate) fn network_config(&self) -> Result<NetworkConfig, ProviderError> {
        if self
            .network
            .modules
            .keys()
            .any(|id| id.starts_with("provider."))
        {
            return Err(ProviderError::new(
                "network module prefix provider. is reserved",
            ));
        }
        let mut network = self.network.clone();
        for (p, provider) in self.providers.iter().enumerate() {
            let profile = if let Some(id) = &provider.network_profile {
                let module = self.network.modules.get(id).ok_or_else(|| {
                    ProviderError::new("provider references an unknown network_profile")
                })?;
                if module.kind != crate::network::ModuleKind::Agent {
                    return Err(ProviderError::new(
                        "provider network_profile must have agent caller class",
                    ));
                }
                module.clone()
            } else {
                ModuleConfig::agent()
            };
            for (k, key) in provider.keys.iter().enumerate() {
                let mut module = profile.clone();
                // The router owns failover, cooldown and attempt accounting. A
                // transport-level retry behind its back could duplicate a POST
                // whose response was already partially consumed.
                module.retry = RetryPolicy::none();
                module.proxy = key
                    .proxy
                    .clone()
                    .or_else(|| provider.proxy.clone())
                    .or(module.proxy);
                network.modules.insert(module_id(p, k), module);
            }
        }
        Ok(network)
    }

    /// Explains only explicitly configured candidates; no credentials are resolved.
    pub fn explain_route(&self, route: Option<&str>) -> Result<Value, ProviderError> {
        self.validate()?;
        let name = route.unwrap_or(&self.default_route);
        let route = self
            .routes
            .get(name)
            .ok_or_else(|| ProviderError::new("unknown route"))?;
        let candidates: Vec<Value> = route.candidates.iter().map(|target| {
            let provider = self.providers.iter().find(|p| p.id == target.provider);
            let keys: Vec<Value> = provider.into_iter().flat_map(|p| p.keys.iter())
                .filter(|key| target.keys.is_empty() || target.keys.contains(&key.id))
                .map(|key| json!({"id":key.id,"enabled":key.enabled,"weight":key.weight,"max_in_flight":key.max_in_flight}))
                .collect();
            json!({"provider":target.provider,"model":target.model,"priority":target.priority,"weight":target.weight,
                "return_tool_call_details":provider.is_none_or(|p| p.return_tool_call_details),
                "cache_domain":provider.and_then(|p| p.cache_domain.as_deref()),"keys":keys})
        }).collect();
        Ok(
            json!({"route":name,"strategy":route.strategy,"max_attempts":route.max_attempts,
            "total_timeout_millis":route.total_timeout_millis,"warm_wait_millis":route.warm_wait_millis,
            "candidates":candidates,
            "note":"offline configuration only; runtime cooldown and in-flight counts are not sampled"}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> ProvidersConfig {
        serde_json::from_value(
            json!({"providers":[{"id":"p","protocol":"openai_chat","keys":[
            {"id":"k","secret":{"source":"env","name":"UNSET_PROVIDER_KEY"}}
        ]}],"routes":{"default":{"candidates":[{"provider":"p","model":"upstream-model"}]}}}),
        )
        .unwrap()
    }

    #[test]
    fn validation_is_offline_and_preserves_network_classes() {
        let cfg = settings();
        cfg.validate().unwrap();
        assert_eq!(
            cfg.network_config().unwrap().modules["provider.0.0"].kind,
            crate::network::ModuleKind::Agent
        );
        assert_eq!(
            cfg.explain_route(None).unwrap()["candidates"][0]["keys"][0]["id"],
            "k"
        );
    }

    #[test]
    fn tool_call_details_are_opt_out_and_round_trip_without_changing_old_documents() {
        use crate::providers::store::{encode_config, parse_config_bytes, ConfigFormat};
        use crate::tool_detail::ToolDetail;

        let mut cfg = settings();
        assert!(cfg.providers[0].return_tool_call_details);
        assert_eq!(cfg.providers[0].tool_detail(), ToolDetail::Full);
        // Existing documents keep their exact bytes when the flag is at its default.
        let encoded = encode_config(ConfigFormat::Json, &cfg).unwrap();
        let text = String::from_utf8(encoded).unwrap();
        assert!(!text.contains("return_tool_call_details"));

        cfg.providers[0].return_tool_call_details = false;
        assert_eq!(cfg.providers[0].tool_detail(), ToolDetail::ErrorsOnly);
        let encoded = encode_config(ConfigFormat::Json, &cfg).unwrap();
        let text = String::from_utf8(encoded.clone()).unwrap();
        assert!(text.contains("\"return_tool_call_details\": false"));
        let parsed = parse_config_bytes(ConfigFormat::Json, &encoded).unwrap();
        assert!(!parsed.providers[0].return_tool_call_details);
        assert_eq!(
            parsed.explain_route(None).unwrap()["candidates"][0]["return_tool_call_details"],
            false
        );
    }

    #[test]
    fn network_profiles_preserve_host_policy_without_promoting_tools() {
        let mut cfg = settings();
        let mut profile = ModuleConfig::agent();
        profile.proxy = Some(ProxyRoute::Direct);
        profile.retry.max_retries = 0;
        cfg.network.modules.insert("corporate".into(), profile);
        cfg.providers[0].network_profile = Some("corporate".into());
        cfg.validate().unwrap();
        let network = cfg.network_config().unwrap();
        assert_eq!(network.modules["provider.0.0"].retry.max_retries, 0);
        assert_eq!(
            network.modules["provider.0.0"].proxy,
            Some(ProxyRoute::Direct)
        );
        cfg.network
            .modules
            .insert("corporate".into(), ModuleConfig::tool());
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn proxy_credentials_belong_in_fields_not_the_url() {
        let mut cfg = settings();
        cfg.providers[0].proxy = Some(ProxyRoute::Proxy {
            url: "socks5h://proxy.invalid:1080".into(),
            username: Some("user".into()),
            password: Some("secret".into()),
        });
        cfg.validate()
            .expect("separate credential fields are accepted");
        cfg.providers[0].proxy = Some(ProxyRoute::Proxy {
            url: "socks5h://user:secret@proxy.invalid:1080".into(),
            username: None,
            password: None,
        });
        assert!(
            cfg.validate().is_err(),
            "credentials embedded in a proxy URL must be rejected"
        );
    }

    #[test]
    fn references_and_reserved_headers_fail_closed() {
        let mut cfg = settings();
        cfg.routes.get_mut("default").unwrap().candidates[0]
            .keys
            .push("unknown".into());
        assert!(cfg.validate().is_err());
        cfg.routes.get_mut("default").unwrap().candidates[0]
            .keys
            .clear();
        cfg.providers[0]
            .headers
            .insert("HOST".into(), "secret".into());
        assert!(cfg.validate().is_err());
        cfg.providers[0].headers.clear();
        cfg.providers[0].base_url = Some("https://user:secret@example.test/".into());
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn configuration_debug_does_not_include_secrets() {
        let mut cfg = settings();
        cfg.providers[0].keys[0].secret = SecretSource::Inline {
            value: "do-not-log-this".into(),
        };
        cfg.providers[0]
            .headers
            .insert("x-custom-token".into(), "hidden-header".into());
        let debug = format!(
            "{cfg:?} {:?} {:?}",
            cfg.providers[0], cfg.providers[0].keys[0]
        );
        assert!(!debug.contains("do-not-log-this"));
        assert!(!debug.contains("hidden-header"));
    }
}

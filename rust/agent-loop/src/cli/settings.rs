use lll_agent_loop::NetworkConfig;
use serde::{Deserialize, Serialize};
use std::env;
use std::fs::File;
use std::io::Read;
use std::path::Path;

const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
const API_KEY_ENV: &str = "LLL_AGENT_API_KEY";

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Settings {
    pub(super) base_url: String,
    pub(super) model: String,
    pub(super) api_key_env: Option<String>,
    pub(super) stream_request: bool,
    pub(super) stream_response: bool,
    pub(super) self_optimization: bool,
    pub(super) network: NetworkConfig,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-4o-mini".into(),
            api_key_env: Some(API_KEY_ENV.into()),
            stream_request: true,
            stream_response: true,
            self_optimization: false,
            network: NetworkConfig {
                strict_security: true,
                ..NetworkConfig::default()
            },
        }
    }
}

// Deserializing the typed settings below preserves duplicate-field detection
// and validation. This view only detects whether the caller set strict mode.
#[derive(Default, Deserialize)]
#[serde(default)]
struct NetworkDefaults {
    network: StrictModeSetting,
}

#[derive(Default, Deserialize)]
struct StrictModeSetting {
    strict_security: Option<bool>,
}

impl Settings {
    pub(super) fn load(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|_| "could not open the configuration file")?;
        let mut bytes = Vec::new();
        file.take(MAX_CONFIG_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "could not read the configuration file")?;
        if bytes.len() as u64 > MAX_CONFIG_BYTES {
            return Err("configuration file exceeds 4 MiB".into());
        }
        Self::parse(&bytes)
    }

    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let mut settings: Self = serde_json::from_slice(bytes).map_err(|error| {
            format!(
                "invalid configuration JSON at line {}, column {}",
                error.line(),
                error.column()
            )
        })?;
        let defaults: NetworkDefaults =
            serde_json::from_slice(bytes).map_err(|_| "could not determine the network policy")?;
        settings.network.strict_security = defaults.network.strict_security.unwrap_or(true);
        if settings.model.trim().is_empty() {
            return Err("model must be nonempty".into());
        }
        settings
            .network
            .validate()
            .map_err(|error| error.to_string())?;
        Ok(settings)
    }

    pub(super) fn api_key(&self) -> Result<Option<String>, String> {
        let Some(name) = self.api_key_env.as_deref() else {
            return Ok(None);
        };
        // Reject invalid names before querying the OS. Never write an environment
        // value, config contents or a provider-supplied diagnostic to stderr.
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err("api_key_env must name an environment variable".into());
        }
        env::var(name)
            .ok()
            .filter(|key| !key.trim().is_empty())
            .map(Some)
            .ok_or_else(|| "the configured API key environment variable is missing or empty".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supplies_defaults_when_only_network_tuning_is_present() {
        let settings = Settings::parse(br#"{"network":{"io":{"worker_threads":3}}}"#).unwrap();
        assert_eq!(settings.network.io.worker_threads, 3);
        assert!(settings.network.strict_security);
        assert!(settings.stream_request);
        assert!(settings.stream_response);
        let override_policy = Settings::parse(br#"{"network":{"strict_security":false}}"#).unwrap();
        assert!(!override_policy.network.strict_security);
    }

    #[test]
    fn rejects_credentials_in_the_config_and_redacts_parser_values() {
        let error = Settings::parse(br#"{"api_key":"private"}"#).err().unwrap();
        assert!(!error.contains("private"));
        assert!(Settings::parse(br#"{"network":{"io":{"worker_threads":0}}}"#).is_err());
        assert!(Settings::parse(
            br#"{"network":{"strict_security":true,"strict_security":false}}"#
        )
        .is_err());
    }
}

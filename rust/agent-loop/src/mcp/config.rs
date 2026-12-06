use crate::network::header::{HeaderMap, HeaderName, HeaderValue};
use crate::network::{Method, ModuleConfig, ModuleKind, NetworkConfig, NetworkRequest};
use crate::tool::ToolExecutionMode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

/// Host-owned MCP configuration, never part of a model-visible tool schema.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpConfig {
    #[serde(deserialize_with = "super::import::unique_map")]
    pub servers: BTreeMap<String, McpServerConfig>,
    #[serde(skip)]
    pub(crate) base_dir: PathBuf,
}

impl McpConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let mut bytes = Vec::new();
        File::open(path)
            .map_err(|_| "could not open MCP configuration")?
            .take(MAX_CONFIG_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "could not read MCP configuration")?;
        if bytes.len() as u64 > MAX_CONFIG_BYTES {
            return Err("MCP configuration exceeds 4 MiB".into());
        }
        let text =
            std::str::from_utf8(&bytes).map_err(|_| "MCP configuration must be UTF-8 JSON")?;
        let mut config = Self::from_json(text)?;
        config.base_dir = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.servers.len() > 32 {
            return Err("at most 32 MCP servers may be configured".into());
        }
        for (id, server) in &self.servers {
            if id.is_empty()
                || id.len() > 24
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err("MCP server ids must contain 1-24 ASCII letters, digits, underscores or hyphens".into());
            }
            server.validate()?;
        }
        Ok(())
    }

    pub(crate) fn prepare_network(&self, network: &mut NetworkConfig) -> Result<(), String> {
        self.validate()?;
        let http_servers = self
            .servers
            .values()
            .filter(|server| {
                server.enabled && !matches!(&server.transport, McpTransportConfig::Stdio { .. })
            })
            .count();
        if http_servers > 0 && network.io.max_in_flight_requests < http_servers + 2 {
            return Err(
                "MCP event streams require a free network slot for calls and cancellation".into(),
            );
        }
        for (id, server) in self.servers.iter().filter(|(_, server)| server.enabled) {
            let Some(module) = server.transport.module(id) else {
                continue;
            };
            match network.modules.get(&module) {
                Some(config) if config.kind != ModuleKind::Tool => {
                    return Err("MCP requires a tool-class network module".into())
                }
                Some(_) => {}
                None if server.transport.explicit_module().is_some() => {
                    return Err("configured MCP network module does not exist".into())
                }
                None => {
                    network.modules.insert(module, ModuleConfig::tool());
                }
            }
        }
        network
            .validate()
            .map_err(|_| "invalid MCP network configuration".into())
    }
}

/// Configuration applies to one trusted, explicitly enabled server process or URL.
#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpServerConfig {
    pub transport: McpTransportConfig,
    pub enabled: bool,
    pub startup_timeout_millis: u64,
    pub request_timeout_millis: u64,
    pub allowed_tools: Option<Vec<String>>,
    pub default_policy: McpToolPolicy,
    #[serde(deserialize_with = "super::import::unique_map")]
    pub tools: BTreeMap<String, McpToolPolicy>,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            transport: McpTransportConfig::default(),
            enabled: true,
            startup_timeout_millis: 10_000,
            request_timeout_millis: 60_000,
            allowed_tools: None,
            default_policy: McpToolPolicy::default(),
            tools: BTreeMap::new(),
        }
    }
}

impl McpServerConfig {
    fn validate(&self) -> Result<(), String> {
        if self.startup_timeout_millis == 0
            || self.startup_timeout_millis > 300_000
            || self.request_timeout_millis == 0
            || self.request_timeout_millis > 86_400_000
        {
            return Err(
                "MCP startup timeout must be 1-300000ms and request timeout 1-86400000ms".into(),
            );
        }
        if self
            .allowed_tools
            .as_ref()
            .is_some_and(|tools| tools.len() > 1024)
            || self.tools.len() > 1024
        {
            return Err("MCP tool policy exceeds the 1024-tool limit".into());
        }
        // Disabled entries still undergo shape validation, but do not resolve secrets.
        match &self.transport {
            McpTransportConfig::Stdio {
                command, args, env, ..
            } => {
                if command.trim().is_empty()
                    || command.contains('\0')
                    || args.iter().any(|arg| arg.contains('\0'))
                    || args.len() > 256
                    || env.len() > 128
                {
                    return Err("invalid MCP child process configuration".into());
                }
                for (key, value) in env {
                    validate_env_name(key)?;
                    value.validate()?;
                }
            }
            McpTransportConfig::StreamableHttp { url, headers, .. }
            | McpTransportConfig::Sse { url, headers, .. } => {
                let request =
                    NetworkRequest::new(Method::GET, url).map_err(|_| "invalid MCP server URL")?;
                if request.url.fragment().is_some() {
                    return Err("MCP server URL must not contain a fragment".into());
                }
                if headers.len() > 128 {
                    return Err("too many MCP request headers".into());
                }
                for (name, value) in headers {
                    validate_header_name(name)?;
                    value.validate()?;
                    if let McpHeaderValue::Text(value) = value {
                        HeaderValue::from_str(value)
                            .map_err(|_| "invalid MCP request header value")?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn policy(&self, name: &str) -> McpToolPolicy {
        self.tools.get(name).copied().unwrap_or(self.default_policy)
    }
}

/// Transport and credentials are owned by the host, not tool call arguments.
#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpTransportConfig {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default, deserialize_with = "super::import::unique_map")]
        env: BTreeMap<String, McpHeaderValue>,
        #[serde(default)]
        cwd: Option<PathBuf>,
    },
    StreamableHttp {
        url: String,
        #[serde(default, deserialize_with = "super::import::unique_map")]
        headers: BTreeMap<String, McpHeaderValue>,
        #[serde(default)]
        network_module: Option<String>,
    },
    Sse {
        url: String,
        #[serde(default, deserialize_with = "super::import::unique_map")]
        headers: BTreeMap<String, McpHeaderValue>,
        #[serde(default)]
        network_module: Option<String>,
    },
}

impl Default for McpTransportConfig {
    fn default() -> Self {
        Self::Stdio {
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
        }
    }
}

impl McpTransportConfig {
    pub(crate) fn explicit_module(&self) -> Option<&str> {
        match self {
            Self::Stdio { .. } => None,
            Self::StreamableHttp { network_module, .. } | Self::Sse { network_module, .. } => {
                network_module.as_deref()
            }
        }
    }

    pub(crate) fn module(&self, id: &str) -> Option<String> {
        match self {
            Self::Stdio { .. } => None,
            _ => Some(
                self.explicit_module()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("mcp.{id}")),
            ),
        }
    }
}

/// A literal user header/environment value or a reference to a host environment variable.
/// Debug output intentionally hides both values and environment variable names.
#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum McpHeaderValue {
    Text(String),
    Environment(McpEnvironmentValue),
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpEnvironmentValue {
    pub env: String,
}

impl fmt::Debug for McpHeaderValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl McpHeaderValue {
    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Text(value) if value.len() > 16_384 || value.contains('\0') => {
                Err("invalid MCP configuration value".into())
            }
            Self::Environment(source) => validate_env_name(&source.env),
            _ => Ok(()),
        }
    }

    pub(crate) fn resolve(&self) -> Result<String, String> {
        let value = match self {
            Self::Text(value) => value.clone(),
            Self::Environment(source) => {
                std::env::var(&source.env).map_err(|_| "MCP environment value is unavailable")?
            }
        };
        if value.len() > 16_384 || value.contains('\0') {
            return Err("invalid MCP environment value".into());
        }
        Ok(value)
    }
}

pub(crate) fn resolve_headers(
    headers: &BTreeMap<String, McpHeaderValue>,
) -> Result<HeaderMap, String> {
    let mut resolved = HeaderMap::new();
    for (name, source) in headers {
        let name = validate_header_name(name)?;
        let mut value = HeaderValue::from_str(&source.resolve()?)
            .map_err(|_| "invalid MCP request header value")?;
        value.set_sensitive(true);
        if resolved.insert(name, value).is_some() {
            return Err("duplicate MCP request header".into());
        }
    }
    Ok(resolved)
}

fn validate_header_name(name: &str) -> Result<HeaderName, String> {
    let name =
        HeaderName::from_bytes(name.as_bytes()).map_err(|_| "invalid MCP request header name")?;
    if matches!(
        name.as_str(),
        "host"
            | "content-length"
            | "content-type"
            | "content-encoding"
            | "expect"
            | "accept"
            | "connection"
            | "transfer-encoding"
            | "proxy-authorization"
            | "proxy-connection"
            | "upgrade"
            | "te"
            | "trailer"
            | "last-event-id"
    ) || name.as_str().starts_with("mcp-")
    {
        return Err("MCP transport-managed request header cannot be overridden".into());
    }
    Ok(name)
}

fn validate_env_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 256
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err("invalid MCP environment variable name".into());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum McpExecutionMode {
    #[default]
    Foreground,
    BackgroundPoll,
    BackgroundLinear,
}

impl From<McpExecutionMode> for ToolExecutionMode {
    fn from(mode: McpExecutionMode) -> Self {
        match mode {
            McpExecutionMode::Foreground => Self::Foreground,
            McpExecutionMode::BackgroundPoll => Self::BackgroundPoll,
            McpExecutionMode::BackgroundLinear => Self::BackgroundLinear,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpToolPolicy {
    pub execution: McpExecutionMode,
    pub requires_approval: bool,
}

impl Default for McpToolPolicy {
    fn default() -> Self {
        Self {
            execution: McpExecutionMode::Foreground,
            requires_approval: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn network_modules_are_tool_identities_without_changing_existing_policy() {
        let config: McpConfig = serde_json::from_value(json!({"servers":{"demo":{"transport":{"type":"sse","url":"https://example.invalid/sse"}}}})).unwrap();
        let mut network = NetworkConfig::default();
        let model = network.modules["model"].clone();
        config.prepare_network(&mut network).unwrap();
        assert_eq!(network.modules["model"], model);
        assert_eq!(network.modules["mcp.demo"].kind, ModuleKind::Tool);
        assert_eq!(network.modules["mcp.demo"].retry.max_retries, 0);
        network
            .modules
            .insert("mcp.demo".into(), ModuleConfig::agent());
        assert!(config.prepare_network(&mut network).is_err());
    }

    #[test]
    fn headers_allow_host_credentials_but_reject_protocol_and_framing_overrides() {
        for name in [
            "Host",
            "Content-Length",
            "MCP-Session-Id",
            "Transfer-Encoding",
            "mcp-protocol-version",
            "Accept",
        ] {
            assert!(validate_header_name(name).is_err());
        }
        let mut headers = BTreeMap::new();
        headers.insert(
            "Authorization".into(),
            McpHeaderValue::Text("Bearer user-secret".into()),
        );
        headers.insert("X-User".into(), McpHeaderValue::Text("custom".into()));
        let resolved = resolve_headers(&headers).unwrap();
        assert_eq!(resolved["authorization"], "Bearer user-secret");
        assert!(resolved["authorization"].is_sensitive());
        headers.insert("x-user".into(), McpHeaderValue::Text("duplicate".into()));
        assert!(resolve_headers(&headers).is_err());
        assert!(!format!("{:?}", McpHeaderValue::Text("private".into())).contains("private"));
    }

    #[test]
    fn strict_config_rejects_unknown_fields_invalid_ids_and_secret_header_injection() {
        assert!(serde_json::from_value::<McpConfig>(json!({"servers":{},"headers":{}})).is_err());
        let bad: McpConfig = serde_json::from_value(
            json!({"servers":{"bad/name":{"transport":{"type":"stdio","command":"server"}}}}),
        )
        .unwrap();
        assert!(bad.validate().is_err());
        let bad: McpConfig = serde_json::from_value(json!({"servers":{"demo":{"transport":{"type":"sse","url":"https://example.invalid/sse","headers":{"X-Token":"secret\r\nInjected: bad"}}}}})).unwrap();
        let error = bad.validate().unwrap_err();
        assert!(!error.contains("secret"));
        assert!(!error.contains("Injected"));
    }
}

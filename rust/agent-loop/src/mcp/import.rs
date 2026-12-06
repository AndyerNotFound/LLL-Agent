//! Import common desktop/CLI MCP JSON without accepting model-controlled transport options.
use super::{McpConfig, McpHeaderValue, McpServerConfig, McpTransportConfig};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(untagged)]
enum Document {
    Native(McpConfig),
    Imported(ImportedConfig),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportedConfig {
    #[serde(rename = "mcpServers", deserialize_with = "unique_map")]
    servers: BTreeMap<String, ImportedServer>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportedServer {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default, deserialize_with = "unique_map")]
    env: BTreeMap<String, McpHeaderValue>,
    #[serde(default)]
    cwd: Option<PathBuf>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default, deserialize_with = "unique_map")]
    headers: BTreeMap<String, McpHeaderValue>,
    #[serde(default)]
    disabled: bool,
}

impl McpConfig {
    /// Parse native `servers` or common `mcpServers` JSON. This does not start
    /// processes, connect to servers or resolve credentials; `.build()` does.
    pub fn from_json(text: &str) -> Result<Self, String> {
        if text.len() > 4 * 1024 * 1024 {
            return Err("MCP configuration exceeds 4 MiB".into());
        }
        let document: Document =
            serde_json::from_str(text).map_err(|_| "invalid MCP configuration JSON")?;
        let config = match document {
            Document::Native(config) => config,
            Document::Imported(imported) => {
                let mut config = McpConfig::default();
                for (id, server) in imported.servers {
                    config.servers.insert(id, server.convert()?);
                }
                config
            }
        };
        config.validate()?;
        Ok(config)
    }
}

impl ImportedServer {
    fn convert(self) -> Result<McpServerConfig, String> {
        let kind =
            self.kind
                .as_deref()
                .unwrap_or(if self.url.is_some() { "http" } else { "stdio" });
        let transport = match kind {
            "stdio" => {
                if self.url.is_some() || !self.headers.is_empty() {
                    return Err("stdio MCP imports cannot contain HTTP transport settings".into());
                }
                McpTransportConfig::Stdio {
                    command: self.command.ok_or("stdio MCP import requires a command")?,
                    args: self.args,
                    env: self.env,
                    cwd: self.cwd,
                }
            }
            "http" | "streamable_http" | "streamable-http" | "sse" => {
                if self.command.is_some()
                    || !self.args.is_empty()
                    || !self.env.is_empty()
                    || self.cwd.is_some()
                {
                    return Err("HTTP MCP imports cannot contain process settings".into());
                }
                let url = self.url.ok_or("HTTP MCP import requires a URL")?;
                if kind == "sse" {
                    McpTransportConfig::Sse {
                        url,
                        headers: self.headers,
                        network_module: None,
                    }
                } else {
                    McpTransportConfig::StreamableHttp {
                        url,
                        headers: self.headers,
                        network_module: None,
                    }
                }
            }
            _ => return Err("unsupported MCP import transport type".into()),
        };
        Ok(McpServerConfig {
            transport,
            enabled: !self.disabled,
            ..McpServerConfig::default()
        })
    }
}

/// Reject duplicate object keys instead of silently letting later credentials,
/// commands, server identities or tool policies replace earlier values.
pub(super) fn unique_map<'de, D, T>(deserializer: D) -> Result<BTreeMap<String, T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Unique<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Unique<T> {
        type Value = BTreeMap<String, T>;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an object with unique keys")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
            let mut map = BTreeMap::new();
            while let Some((key, value)) = access.next_entry::<String, T>()? {
                if map.insert(key, value).is_some() {
                    return Err(de::Error::custom("duplicate MCP configuration key"));
                }
            }
            Ok(map)
        }
    }
    deserializer.deserialize_map(Unique(PhantomData))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_common_stdio_json_without_shell_execution_or_environment_expansion() {
        let config = McpConfig::from_json(r#"{"mcpServers":{"local":{"command":"server","args":["argument with spaces"],"env":{"TOKEN":"${NO_EXPANSION}"},"cwd":"tools"}}}"#).unwrap();
        match &config.servers["local"].transport {
            McpTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            } => {
                assert_eq!(command, "server");
                assert_eq!(args, &["argument with spaces"]);
                assert_eq!(env["TOKEN"].resolve().unwrap(), "${NO_EXPANSION}");
                assert_eq!(cwd.as_ref().unwrap(), &PathBuf::from("tools"));
            }
            _ => panic!("expected stdio import"),
        }
        assert!(config.servers["local"].default_policy.requires_approval);
    }

    #[test]
    fn imports_streamable_http_and_legacy_sse_with_user_headers() {
        let config = McpConfig::from_json(r#"{"mcpServers":{"remote":{"type":"http","url":"https://example.invalid/mcp","headers":{"Authorization":{"env":"USER_MCP_TOKEN"}}},"legacy":{"type":"sse","url":"https://example.invalid/sse","headers":{"X-User":"value"},"disabled":true}}}"#).unwrap();
        assert!(matches!(
            &config.servers["remote"].transport,
            McpTransportConfig::StreamableHttp { .. }
        ));
        assert!(matches!(
            &config.servers["legacy"].transport,
            McpTransportConfig::Sse { .. }
        ));
        assert!(!config.servers["legacy"].enabled);
    }

    #[test]
    fn imports_native_documents_and_rejects_ambiguous_or_duplicate_entries() {
        assert!(McpConfig::from_json(r#"{"servers":{}}"#).is_ok());
        for text in [
            r#"{"mcpServers":{"x":{"command":"server","url":"https://example.invalid"}}}"#,
            r#"{"mcpServers":{"x":{"type":"sse","url":"https://example.invalid","command":"server"}}}"#,
            r#"{"mcpServers":{},"servers":{}}"#,
            r#"{"mcpServers":{"x":{"command":"one"},"x":{"command":"two"}}}"#,
            r#"{"servers":{"x":{"transport":{"type":"stdio","command":"one"}},"x":{"transport":{"type":"stdio","command":"two"}}}}"#,
            r#"{"mcpServers":{"x":{"command":"one","env":{"TOKEN":"first","TOKEN":"second"}}}}"#,
        ] {
            assert!(
                McpConfig::from_json(text).is_err(),
                "ambiguous input must fail"
            );
        }
    }
}

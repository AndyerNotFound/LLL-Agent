//! MCP tools backed by the official Rust SDK.
//!
//! Hosts configure transports, credentials and execution policy before the agent
//! is built. Models see only each remote tool's input schema. All HTTP traffic
//! uses the agent's tool-class network modules; an HTTP error never silently
//! replays a tools/call request. See `docs/mcp.md` for CLI configuration.

mod config;
mod http;
mod import;
mod runtime;
mod sse;
mod tool;
#[cfg(test)]
mod transport_tests;

pub use config::{
    McpConfig, McpEnvironmentValue, McpExecutionMode, McpHeaderValue, McpServerConfig,
    McpToolPolicy, McpTransportConfig,
};

use crate::agent_loop::AgentRuntime;
use crate::tool::{CancellationToken, Tool, ToolSchema};
use rmcp::model::PaginatedRequestParams;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

/// Owned by GenericAgent, not its background workers. Dropping the host cancels
/// MCP work even if worker-held runtime/tool registry clones are still alive.
#[derive(Default)]
pub(crate) struct Lifetime(CancellationToken);

impl Drop for Lifetime {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub(crate) fn install(runtime: &AgentRuntime, config: McpConfig) -> Result<Lifetime, String> {
    let lifetime = Lifetime::default();
    if config.servers.values().all(|server| !server.enabled) {
        return Ok(lifetime);
    }
    let executor = runtime::Executor::new()?;
    let mut adapters: Vec<Arc<dyn Tool>> = Vec::new();
    let mut names = BTreeSet::new();
    for (id, server) in config.servers.iter().filter(|(_, server)| server.enabled) {
        let module = server
            .transport
            .module(id)
            .map(|name| {
                runtime
                    .network()
                    .map_err(|_| "could not initialize MCP network")?
                    .tool_module(&name)
                    .map_err(|_| "could not bind MCP tool network identity")
            })
            .transpose()?;
        let startup = CancellationToken::default()
            .with_timeout(Duration::from_millis(server.startup_timeout_millis));
        let session = runtime::connect(
            executor.clone(),
            server,
            config.base_dir.clone(),
            module,
            runtime.config().network.limits.max_response_bytes,
            runtime.config().network.io.max_in_flight_requests,
            &startup,
        )?;
        let peer = session.peer();
        let tools = executor.run(&startup, async move {
            let mut cursor = None;
            let mut seen = BTreeSet::new();
            let mut tools = Vec::new();
            for _ in 0..64 {
                let page = peer
                    .list_tools(Some(PaginatedRequestParams::default().with_cursor(cursor)))
                    .await
                    .map_err(|_| "MCP tool discovery failed")?;
                tools.extend(page.tools);
                if tools.len() > 1024 {
                    return Err("MCP catalog exceeds the 1024-tool limit".into());
                }
                let Some(next) = page.next_cursor else {
                    return Ok(tools);
                };
                if !seen.insert(next.clone()) {
                    return Err("MCP catalog has a repeated pagination cursor".into());
                }
                cursor = Some(next);
            }
            Err("MCP catalog exceeds the 64-page limit".into())
        })?;
        let mut remote_names = BTreeSet::new();
        for remote in tools {
            let remote_name = remote.name.to_string();
            if remote_name.is_empty()
                || remote_name.len() > 1024
                || !remote_names.insert(remote_name.clone())
            {
                return Err(
                    "MCP catalog contains an empty, oversized or duplicate tool name".into(),
                );
            }
            if server
                .allowed_tools
                .as_ref()
                .is_some_and(|allowed| !allowed.contains(&remote_name))
            {
                continue;
            }
            let name = local_name(id, &remote_name);
            if !names.insert(name.clone()) {
                return Err("MCP tool name collision".into());
            }
            let parameters = remote.schema_as_json_value();
            if serde_json::to_vec(&parameters)
                .map_err(|_| "invalid MCP tool schema")?
                .len()
                > 262_144
            {
                return Err("MCP tool schema exceeds 256 KiB".into());
            }
            let description = remote.description.as_deref().unwrap_or("Remote MCP tool");
            if description.len() > 8192 {
                return Err("MCP tool description exceeds 8 KiB".into());
            }
            let schema = ToolSchema {
                name,
                description: format!("[MCP server {id}] {description}"),
                parameters,
            };
            adapters.push(Arc::new(tool::McpTool {
                schema,
                policy: server.policy(&remote_name),
                remote_name,
                session: session.clone(),
                shutdown: lifetime.0.clone(),
                request_timeout_millis: server.request_timeout_millis,
                max_result_bytes: runtime.config().network.limits.max_response_bytes,
            }));
        }
    }
    // Validate every server/catalog before publishing any tool. A failed startup
    // cannot leave a partially registered set or overwrite an existing native tool.
    runtime.tools().register_batch(adapters)?;
    Ok(lifetime)
}

fn local_name(server: &str, remote: &str) -> String {
    let direct = format!("mcp__{server}__{remote}");
    if direct.len() <= 64
        && remote
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        direct
    } else {
        let key = crate::task_key::idempotency_key(
            "mcp",
            server,
            "tool",
            &serde_json::Value::String(remote.to_owned()),
        );
        let hash = key
            .strip_prefix("tool:")
            .expect("fixed idempotency-key prefix");
        format!("mcp__{server}__h_{hash}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_are_stable_provider_safe_and_namespaced() {
        assert_eq!(local_name("demo", "echo"), "mcp__demo__echo");
        assert_ne!(local_name("one", "echo"), local_name("two", "echo"));
        for remote in [
            "tool/with/slashes".to_string(),
            "verylong".repeat(80),
            "水妖".into(),
        ] {
            let name = local_name("demo", &remote);
            assert_eq!(name, local_name("demo", &remote));
            assert!(name.len() <= 64);
            assert!(name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
        }
    }
}

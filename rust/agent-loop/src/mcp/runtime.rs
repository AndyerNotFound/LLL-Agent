use super::config::{resolve_headers, McpServerConfig, McpTransportConfig};
use super::{http, sse};
use crate::network::ModuleClient;
use crate::tool::CancellationToken;
use rmcp::model::{ClientCapabilities, ClientConfig, Implementation, ProtocolVersion};
use rmcp::service::{Peer, RunningService};
use rmcp::{RoleClient, ServiceExt};
use std::future::Future;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tokio::runtime::{Builder, Runtime};

/// A separate asynchronous executor bridges synchronous Tool implementations to rmcp.
/// It never blocks/drops a Tokio runtime from inside a caller's runtime.
pub(super) struct Executor {
    runtime: Option<Runtime>,
}

impl Executor {
    pub(super) fn new() -> Result<Arc<Self>, String> {
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("lll-mcp")
            .enable_all()
            .build()
            .map_err(|_| "could not initialize MCP executor")?;
        Ok(Arc::new(Self {
            runtime: Some(runtime),
        }))
    }

    pub(super) fn run<T: Send + 'static>(
        &self,
        cancellation: &CancellationToken,
        operation: impl Future<Output = Result<T, String>> + Send + 'static,
    ) -> Result<T, String> {
        check(cancellation)?;
        let (sender, receiver) = mpsc::sync_channel(1);
        let task = self
            .runtime
            .as_ref()
            .expect("live MCP executor")
            .spawn(async move {
                let _ = sender.send(operation.await);
            });
        loop {
            if let Err(error) = check(cancellation) {
                // Dropping rmcp's tools/call future requests protocol-level cancellation.
                // This never retries the original call or claims its effects were undone.
                task.abort();
                return Err(error);
            }
            match receiver.recv_timeout(Duration::from_millis(20)) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("MCP worker stopped".into())
                }
            }
        }
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

pub(super) struct Session {
    service: Option<RunningService<RoleClient, ClientConfig>>,
    pub(super) executor: Arc<Executor>,
}

impl Session {
    pub(super) fn peer(&self) -> Peer<RoleClient> {
        self.service
            .as_ref()
            .expect("live MCP service")
            .peer()
            .clone()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(mut service) = self.service.take() {
            // Retain the executor until child cleanup/HTTP DELETE has completed.
            let keep_alive = self.executor.clone();
            self.executor
                .runtime
                .as_ref()
                .expect("live MCP executor")
                .spawn(async move {
                    let _ = service.close_with_timeout(Duration::from_secs(8)).await;
                    drop(service);
                    drop(keep_alive);
                });
        }
    }
}

pub(super) fn connect(
    executor: Arc<Executor>,
    server: &McpServerConfig,
    base_dir: PathBuf,
    module: Option<ModuleClient>,
    max_response_bytes: usize,
    max_in_flight_requests: usize,
    cancellation: &CancellationToken,
) -> Result<Arc<Session>, String> {
    let transport = server.transport.clone();
    let service = executor.run(cancellation, async move {
        match transport {
            McpTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            } => {
                let mut process = tokio::process::Command::new(command);
                // Never inherit provider credentials, proxy variables or arbitrary host secrets.
                // Explicit host-configured variables are applied after this small OS allowlist.
                process.env_clear();
                for key in [
                    "PATH",
                    "HOME",
                    "USERPROFILE",
                    "SYSTEMROOT",
                    "WINDIR",
                    "TEMP",
                    "TMP",
                    "TMPDIR",
                    "LANG",
                    "LC_ALL",
                ] {
                    if let Some(value) = std::env::var_os(key) {
                        process.env(key, value);
                    }
                }
                process.args(args).kill_on_drop(true);
                for (key, value) in env {
                    process.env(key, value.resolve()?);
                }
                if let Some(cwd) = cwd {
                    process.current_dir(if cwd.is_absolute() {
                        cwd
                    } else {
                        base_dir.join(cwd)
                    });
                }
                let (transport, _) = rmcp::transport::TokioChildProcess::builder(process)
                    .stderr(Stdio::null())
                    .spawn()
                    .map_err(|_| "could not start MCP child process")?;
                handshake(transport, ProtocolVersion::V_2025_11_25).await
            }
            McpTransportConfig::StreamableHttp { url, headers, .. } => {
                let options = http::HttpOptions {
                    url,
                    headers: resolve_headers(&headers)?,
                    max_response_bytes,
                    max_in_flight_requests,
                };
                let transport =
                    http::streamable(module.ok_or("MCP HTTP module is unavailable")?, options)?;
                handshake(transport, ProtocolVersion::V_2025_11_25).await
            }
            McpTransportConfig::Sse { url, headers, .. } => {
                let options = http::HttpOptions {
                    url,
                    headers: resolve_headers(&headers)?,
                    max_response_bytes,
                    max_in_flight_requests,
                };
                let transport =
                    sse::connect(module.ok_or("MCP SSE module is unavailable")?, options).await?;
                handshake(transport, ProtocolVersion::V_2024_11_05).await
            }
        }
    })?;
    Ok(Arc::new(Session {
        service: Some(service),
        executor,
    }))
}

async fn handshake(
    transport: impl rmcp::transport::Transport<RoleClient> + 'static,
    version: ProtocolVersion,
) -> Result<RunningService<RoleClient, ClientConfig>, String> {
    // Do not advertise sampling, elicitation, tasks or schema-driven HTTP headers.
    // The host only authorizes tools, and model arguments must stay in the body.
    let config = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("lll-agent", env!("CARGO_PKG_VERSION")),
    )
    .with_protocol_version(version);
    let service = config
        .serve(transport)
        .await
        .map_err(|_| "MCP initialization failed")?;
    service
        .peer()
        .set_response_cache_config(rmcp::service::ClientCacheConfig::disabled())
        .await;
    Ok(service)
}

fn check(cancellation: &CancellationToken) -> Result<(), String> {
    if cancellation.is_timed_out() {
        Err("MCP request timed out; cancellation requested; execution outcome may be unknown; do not automatically retry".into())
    } else if cancellation.is_cancelled() {
        Err(
            "MCP request cancelled; execution outcome may be unknown; do not automatically retry"
                .into(),
        )
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_prevents_queued_mcp_work_from_starting() {
        let executor = Executor::new().unwrap();
        let token = CancellationToken::default();
        token.cancel();
        let result = executor.run(&token, async {
            panic!("cancelled work must not start");
            #[allow(unreachable_code)]
            Ok::<_, String>(())
        });
        assert!(result.unwrap_err().contains("cancelled"));
    }

    #[test]
    fn inherited_timeout_aborts_a_pending_sdk_operation() {
        let executor = Executor::new().unwrap();
        let token = CancellationToken::default().with_timeout(Duration::from_millis(40));
        let result = executor.run(&token, async {
            std::future::pending::<Result<(), String>>().await
        });
        assert!(result.unwrap_err().contains("timed out"));
    }
}

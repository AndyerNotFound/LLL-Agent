//! Integration contracts between host security, tools, and model retry ownership.
use lll_agent_loop::model::{ModelCompletion, ModelContext};
use lll_agent_loop::network::{ModuleConfig, NetworkErrorKind};
use lll_agent_loop::{
    AgentConfig, AgentRuntime, CancellationToken, Message, ModelClient, ModelFailure,
    ModelFailureKind, Reply, RunStatus, ToolContext, ToolRegistry, Usage,
};
use serde_json::Value;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;

struct ManagedModel {
    calls: AtomicUsize,
    succeed: bool,
}
impl ModelClient for ManagedModel {
    fn manages_network_retries(&self) -> bool {
        true
    }
    fn complete(&self, _: &[Message], _: &[Value], _: &AgentConfig) -> Result<Reply, ModelFailure> {
        panic!("AgentRuntime must supply the shared network context")
    }
    fn complete_with_context(
        &self,
        _: &[Message],
        _: &[Value],
        _: &AgentConfig,
        context: &ModelContext<'_>,
    ) -> Result<ModelCompletion, ModelFailure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(context
            .network
            .expect("managed model has networking")
            .security_mode()
            .is_enabled());
        assert!(!context.cancellation.is_cancelled());
        if self.succeed {
            Ok(ModelCompletion {
                reply: Reply {
                    message: Message::assistant("done"),
                    usage: Usage::default(),
                },
                retries: 2,
            })
        } else {
            Err(
                ModelFailure::new(ModelFailureKind::Transient, "transport budget exhausted")
                    .with_retries(2),
            )
        }
    }
}

#[test]
fn network_managed_failure_is_not_multiplied_by_the_agent_loop() {
    let model = Arc::new(ManagedModel {
        calls: AtomicUsize::new(0),
        succeed: false,
    });
    let config = AgentConfig {
        max_retries: 20,
        retry_backoff_millis: 1,
        ..AgentConfig::default()
    };
    let runtime = AgentRuntime::new(config, model.clone(), ToolRegistry::new());
    // Toggle before lazy initialization as well as after it.
    runtime.security_mode().set_enabled(true);
    let mut agent = runtime.new_loop("session", "main", 0, true);
    let result = agent.run(Some("request"));
    assert_eq!(result.status, RunStatus::Error);
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    assert_eq!(result.retries, 2);
    runtime.security_mode().set_enabled(false);
    assert!(!runtime.network().unwrap().security_mode().is_enabled());
}

#[test]
fn successful_network_retries_are_included_in_run_metrics() {
    let model = Arc::new(ManagedModel {
        calls: AtomicUsize::new(0),
        succeed: true,
    });
    let runtime = AgentRuntime::new(AgentConfig::default(), model.clone(), ToolRegistry::new());
    runtime.security_mode().set_enabled(true);
    let mut agent = runtime.new_loop("session", "main", 0, true);
    let result = agent.run(Some("request"));
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.retries, 2);
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn tool_context_cannot_acquire_an_agent_identity() {
    let model = Arc::new(ManagedModel {
        calls: AtomicUsize::new(0),
        succeed: true,
    });
    let mut config = AgentConfig::default();
    config
        .network
        .modules
        .insert("web-search".into(), ModuleConfig::tool());
    let runtime = AgentRuntime::new(config.clone(), model, ToolRegistry::new());
    let context = ToolContext {
        session_id: "session".into(),
        agent_id: "main".into(),
        depth: 0,
        foreground: true,
        config,
        tasks: runtime.tasks().clone(),
        inbox: runtime.inbox().clone(),
        runtime,
        cancellation: CancellationToken::default(),
    };
    assert_eq!(
        context.network("model").err().unwrap().kind,
        NetworkErrorKind::Forbidden
    );
    assert!(context.network("web-search").is_ok());
    let parent = CancellationToken::default().with_timeout(Duration::from_millis(100));
    let linked = CancellationToken::linked(&parent, &CancellationToken::default());
    assert!(linked.remaining_time().unwrap() <= Duration::from_millis(100));
    assert!(linked.child().remaining_time().is_some());
}

struct OfflineModel;
impl ModelClient for OfflineModel {
    fn complete(&self, _: &[Message], _: &[Value], _: &AgentConfig) -> Result<Reply, ModelFailure> {
        Ok(Reply {
            message: Message::assistant("offline"),
            usage: Usage::default(),
        })
    }
}

#[test]
fn offline_adapters_do_not_initialize_or_depend_on_network_configuration() {
    let mut config = AgentConfig::default();
    config.network.default_proxy = lll_agent_loop::network::ProxyRoute::Proxy {
        url: "deliberately-invalid".into(),
        username: None,
        password: None,
    };
    let runtime = AgentRuntime::new(config, Arc::new(OfflineModel), ToolRegistry::new());
    let result = runtime
        .new_loop("session", "offline", 0, true)
        .run(Some("hello"));
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.output, "offline");
    assert!(
        runtime.network().is_err(),
        "the bad settings were not silently repaired"
    );
}

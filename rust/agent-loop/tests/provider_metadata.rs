#[path = "support/network_server.rs"]
mod network_server;

use lll_agent_loop::model::{ModelClient, ModelContext};
use lll_agent_loop::openai::OpenAiCompatibleClient;
use lll_agent_loop::{AgentConfig, CancellationToken, Message, NetworkClient};
use network_server::{MockServer, Reply};
use serde_json::json;
use std::time::Duration;

#[test]
fn legacy_openai_client_strips_optional_metadata_and_rejects_required_foreign_data() {
    let server =
        MockServer::spawn(|_, _| Reply::text(200, r#"{"choices":[{"message":{"content":"ok"}}]}"#));
    let mut config = AgentConfig::default();
    config.network.trusted_http_hosts = vec!["127.0.0.1".into()];
    let network = NetworkClient::new(config.network.clone()).unwrap();
    let cancellation = CancellationToken::default();
    let context = ModelContext {
        network: Some(&network),
        cancellation: &cancellation,
        cache: None,
    };
    let model = OpenAiCompatibleClient::new(
        &server.url("/v1"),
        None,
        Some("fixture".into()),
        Duration::from_secs(2),
    )
    .unwrap();
    let optional = Message::assistant("previous").with_provider_metadata(
        json!({"gemini":{"required":false,"opaque":"private-metadata-canary"}}),
    );
    assert!(model
        .complete_with_context(&[optional], &[], &config, &context)
        .is_ok());
    let requests = server.requests();
    assert!(!requests[0].body_text().contains("provider_metadata"));
    assert!(!requests[0].body_text().contains("private-metadata-canary"));
    let required = Message::assistant("previous").with_provider_metadata(
        json!({"gemini":{"required":true,"opaque":"private-metadata-canary"}}),
    );
    assert!(model
        .complete_with_context(&[required], &[], &config, &context)
        .is_err());
    assert_eq!(server.hits(), 1);
}

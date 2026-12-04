use agent_inbox::{AgentAddress, AgentInbox, InboxConfig, InboxError};

#[test]
fn child_factories_preserve_the_session_at_each_generation() {
    let root = AgentInbox::new(
        AgentAddress::new("session-a", "root").unwrap(),
        InboxConfig::default(),
    )
    .unwrap();
    let child = root
        .child_factory()
        .create("child", InboxConfig::default())
        .unwrap();
    let grandchild = child
        .child_factory()
        .create("grandchild", InboxConfig::default())
        .unwrap();
    let leaf = grandchild
        .child_factory()
        .create("leaf", InboxConfig::default())
        .unwrap();
    for inbox in [&child, &grandchild, &leaf] {
        assert_eq!(inbox.address().session_id(), "session-a");
    }
    assert_eq!(leaf.address().agent_id(), "leaf");
}

#[test]
fn child_factories_reject_self_identity_invalid_ids_and_invalid_limits() {
    let root = AgentInbox::new(
        AgentAddress::new("session", "root").unwrap(),
        InboxConfig::default(),
    )
    .unwrap();
    let factory = root.child_factory();
    assert!(matches!(
        factory.create("root", InboxConfig::default()),
        Err(InboxError::SameAgentId)
    ));
    assert!(matches!(
        factory.create("", InboxConfig::default()),
        Err(InboxError::InvalidIdentifier)
    ));
    assert!(matches!(
        factory.create(
            "child",
            InboxConfig {
                max_messages: 0,
                ..InboxConfig::default()
            }
        ),
        Err(InboxError::InvalidConfig)
    ));
}

#[test]
fn shutting_down_an_agent_closes_its_approval_mailbox_too() {
    let mut root = AgentInbox::new(
        AgentAddress::new("session", "root").unwrap(),
        InboxConfig::default(),
    )
    .unwrap();
    let receiver = root.approval_receiver();
    root.shutdown_handle().close();
    assert_eq!(receiver.try_receive().err(), Some(InboxError::Closed));
    root.close();
    assert_eq!(receiver.try_receive().err(), Some(InboxError::Closed));
}

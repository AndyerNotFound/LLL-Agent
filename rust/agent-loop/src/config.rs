use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub struct AgentConfig {
    pub max_steps: usize,
    /// Maximum model restarts due to feedback interruption per run, separate from `max_steps`.
    /// Once exhausted, the run returns `MaxSteps` and leaves interrupted feedback queued.
    /// A value of zero ends the run on its first interruption.
    pub max_feedback_interrupts: usize,
    /// Tool-lane capacity of the outbox, shared by the root agent and every managed
    /// child. A call that arrives at a saturated lane queues instead of failing.
    pub max_tool_parallelism: usize,
    /// Run adjacent read-only tools concurrently while fencing writes between them.
    /// Hosts leave this disabled to preserve whole-batch scheduling.
    pub respect_read_only: bool,
    /// Optional per-tool cap inside the tool lane. A tool absent from the map is bounded
    /// only by `max_tool_parallelism`; a value of zero also means "no per-tool bound".
    pub tool_parallel_limits: BTreeMap<String, usize>,
    /// Sub-agent lane capacity. A dispatch beyond it waits in the outbox rather than
    /// returning an admission error; the round starts as soon as a permit is free.
    pub max_subagent_parallelism: usize,
    /// Compaction lane capacity. One is the useful value: a second pass over the same
    /// transcript would only duplicate the first, so a further request waits.
    pub max_compaction_parallelism: usize,
    pub max_background_tasks: usize,
    pub background_worker_threads: usize,
    /// Permit children to select a route explicitly registered by the model adapter.
    pub subagent_model_selection: bool,
    /// Route approval-required child tools to an ancestor agent or the host user,
    /// instead of the host ApprovalHandler. Disable to retain the host policy.
    /// Unanswered approvals have a five-minute fallback when child timeouts are off.
    pub subagent_tool_approval: bool,
    pub max_agent_depth: usize,
    /// Legacy retry budget for custom, non-network-managed model adapters.
    pub max_retries: usize,
    /// Shared transport settings; hosts may deserialize NetworkConfig from CLI settings.
    pub network: crate::network::NetworkConfig,
    pub delivery_max_attempts: usize,
    /// Upper bound on queued in-flight status updates per linear task. Older updates are
    /// dropped first so the newest progress always survives.
    pub task_status_queue_limit: usize,
    pub context_token_limit: usize,
    pub keep_recent_messages: usize,
    /// Per-model compaction rules from the provider document. Empty leaves automatic
    /// compaction off; the legacy `context_token_limit` path keeps working.
    pub compaction: crate::compaction::CompactionConfig,
    /// Enable session-local tool review and host-verified trajectory analysis.
    pub self_optimization: bool,
    /// Maximum number of checkpoints for one goal, including the terminal checkpoint.
    /// Zero disables path search. The optimizer also enforces an internal safety bound.
    pub max_world_states: usize,
    pub tool_timeout_millis: u64,
    pub subagent_timeout_millis: u64,
    pub model: String,
    pub retry_backoff_millis: u64,
    /// Workspace confinement for the file and command tools. The default is
    /// unconfined: no root, so no workspace tool is registered and no network
    /// policy is imposed. A host that names a root gets the jail.
    pub workspace: crate::workspace::WorkspaceConfig,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_steps: 12,
            max_feedback_interrupts: 8,
            max_tool_parallelism: 4,
            respect_read_only: false,
            tool_parallel_limits: BTreeMap::new(),
            max_subagent_parallelism: 2,
            max_compaction_parallelism: 1,
            max_background_tasks: 64,
            background_worker_threads: 4,
            subagent_model_selection: false,
            subagent_tool_approval: true,
            max_agent_depth: 3,
            max_retries: 3,
            network: crate::network::NetworkConfig::default(),
            delivery_max_attempts: 3,
            task_status_queue_limit: 16,
            context_token_limit: 24_000,
            keep_recent_messages: 8,
            compaction: crate::compaction::CompactionConfig::default(),
            self_optimization: false,
            max_world_states: 256,
            tool_timeout_millis: 60_000,
            subagent_timeout_millis: 300_000,
            model: "demo-model".into(),
            retry_backoff_millis: 200,
            workspace: crate::workspace::WorkspaceConfig::unconfined(),
        }
    }
}

impl AgentConfig {
    pub fn estimated_tokens(&self, text: &str) -> usize {
        // A conservative, dependency-free estimate; hosts may compact their own histories.
        text.chars().count().saturating_add(3) / 4
    }
}

#[derive(Clone, Debug)]
pub struct AgentConfig {
    pub max_steps: usize,
    /// Maximum model restarts due to feedback interruption per run, separate from `max_steps`.
    /// Once exhausted, the run returns `MaxSteps` and leaves interrupted feedback queued.
    /// A value of zero ends the run on its first interruption.
    pub max_feedback_interrupts: usize,
    pub max_tool_parallelism: usize,
    pub max_subagent_parallelism: usize,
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
    /// Enable session-local tool review and host-verified trajectory analysis.
    pub self_optimization: bool,
    /// Maximum number of checkpoints for one goal, including the terminal checkpoint.
    /// Zero disables path search. The optimizer also enforces an internal safety bound.
    pub max_world_states: usize,
    pub tool_timeout_millis: u64,
    pub subagent_timeout_millis: u64,
    pub model: String,
    pub retry_backoff_millis: u64,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_steps: 12,
            max_feedback_interrupts: 8,
            max_tool_parallelism: 4,
            max_subagent_parallelism: 2,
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
            self_optimization: false,
            max_world_states: 256,
            tool_timeout_millis: 60_000,
            subagent_timeout_millis: 300_000,
            model: "demo-model".into(),
            retry_backoff_millis: 200,
        }
    }
}

impl AgentConfig {
    pub fn estimated_tokens(&self, text: &str) -> usize {
        // A conservative, dependency-free estimate; hosts may compact their own histories.
        text.chars().count().saturating_add(3) / 4
    }
}

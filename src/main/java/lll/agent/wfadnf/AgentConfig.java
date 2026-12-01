package lll.agent.wfadnf;

/**
 * 一次 Agent 运行的全局参数。
 *
 * <p>这里只有纯数字和字符串，没有任何平台 API，所以同一份配置能在
 * Termux / Android / Windows / Linux / macOS 上原样使用。
 */
public final class AgentConfig {

    /** 单次 run 最多走几轮“模型 → 工具 → 模型”。 */
    public final int maxSteps;
    /** 同一批工具调用里最多并行跑几个（对应设计图 ① 的“是否达到工具并行上限”）。 */
    public final int maxToolParallelism;
    /** 子代理同时最多跑几个（对应设计图 ④ 的“是否达到子代理并行上限”）。 */
    public final int maxSubAgentParallelism;
    /** 子代理嵌套层数上限：main → child → grandchild，超过就拒绝再派。 */
    public final int maxAgentDepth;
    /** 重试次数上限 R（对应设计图 ⑤）。 */
    public final int maxRetries;
    /** 结果回传的最大尝试次数。 */
    public final int deliveryMaxAttempts;
    /** 上下文 token 门限（对应设计图 ⑥）。 */
    public final int contextTokenLimit;
    /** 超过门限且没有前台任务时，是否自动压缩。 */
    public final boolean autoCompact;
    /** 压缩时保留最近多少条消息原文。 */
    public final int keepRecentMessages;
    /** 单个工具执行超时。 */
    public final long toolTimeoutMillis;
    /** 单个子代理整体超时。 */
    public final long subAgentTimeoutMillis;
    /** 传给模型的模型名。 */
    public final String model;

    private AgentConfig(Builder b) {
        this.maxSteps = b.maxSteps;
        this.maxToolParallelism = b.maxToolParallelism;
        this.maxSubAgentParallelism = b.maxSubAgentParallelism;
        this.maxAgentDepth = b.maxAgentDepth;
        this.maxRetries = b.maxRetries;
        this.deliveryMaxAttempts = b.deliveryMaxAttempts;
        this.contextTokenLimit = b.contextTokenLimit;
        this.autoCompact = b.autoCompact;
        this.keepRecentMessages = b.keepRecentMessages;
        this.toolTimeoutMillis = b.toolTimeoutMillis;
        this.subAgentTimeoutMillis = b.subAgentTimeoutMillis;
        this.model = b.model;
    }

    public static Builder builder() {
        return new Builder();
    }

    public static AgentConfig defaults() {
        return new Builder().build();
    }

    public static final class Builder {
        private int maxSteps = 12;
        private int maxToolParallelism = 4;
        private int maxSubAgentParallelism = 2;
        private int maxAgentDepth = 3;
        private int maxRetries = 3;
        private int deliveryMaxAttempts = 3;
        private int contextTokenLimit = 24000;
        private boolean autoCompact = true;
        private int keepRecentMessages = 8;
        private long toolTimeoutMillis = 60_000L;
        private long subAgentTimeoutMillis = 300_000L;
        private String model = "demo-model";

        public Builder maxSteps(int v) { this.maxSteps = v; return this; }
        public Builder maxToolParallelism(int v) { this.maxToolParallelism = Math.max(1, v); return this; }
        public Builder maxSubAgentParallelism(int v) { this.maxSubAgentParallelism = Math.max(1, v); return this; }
        public Builder maxAgentDepth(int v) { this.maxAgentDepth = Math.max(1, v); return this; }
        public Builder maxRetries(int v) { this.maxRetries = Math.max(0, v); return this; }
        public Builder deliveryMaxAttempts(int v) { this.deliveryMaxAttempts = Math.max(1, v); return this; }
        public Builder contextTokenLimit(int v) { this.contextTokenLimit = Math.max(1000, v); return this; }
        public Builder autoCompact(boolean v) { this.autoCompact = v; return this; }
        public Builder keepRecentMessages(int v) { this.keepRecentMessages = Math.max(2, v); return this; }
        public Builder toolTimeoutMillis(long v) { this.toolTimeoutMillis = v; return this; }
        public Builder subAgentTimeoutMillis(long v) { this.subAgentTimeoutMillis = v; return this; }
        public Builder model(String v) { this.model = v; return this; }

        public AgentConfig build() {
            return new AgentConfig(this);
        }
    }
}

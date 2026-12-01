package lll.agent.wfadnf;

import java.util.concurrent.atomic.AtomicBoolean;

/**
 * 工具执行时能看到的东西：谁在跑、跑多深、能不能派子代理、被中止了没。
 *
 * <p>工具本身不许碰平台 API，所有跨平台差异都从这里的接口进来。
 */
public final class ToolContext {

    public final String sessionId;
    public final String agentId;
    public final int depth;
    public final boolean foreground;
    public final AgentConfig config;
    public final EventListener events;
    public final TaskStore tasks;
    public final ToolRegistry registry;
    public final AtomicBoolean aborted;
    /** 派子代理的入口，只有主代理装了；子代理里为 null。 */
    public final SubAgentRunner subAgents;

    public ToolContext(String sessionId, String agentId, int depth, boolean foreground,
                       AgentConfig config, EventListener events, TaskStore tasks,
                       ToolRegistry registry, AtomicBoolean aborted, SubAgentRunner subAgents) {
        this.sessionId = sessionId;
        this.agentId = agentId;
        this.depth = depth;
        this.foreground = foreground;
        this.config = config;
        this.events = events;
        this.tasks = tasks;
        this.registry = registry;
        this.aborted = aborted;
        this.subAgents = subAgents;
    }

    public boolean isAborted() {
        return aborted != null && aborted.get();
    }

    public void checkAbort() throws InterruptedException {
        if (isAborted()) {
            throw new InterruptedException("aborted");
        }
    }

    /** 派生一个子上下文，depth + 1。 */
    public ToolContext child(String childAgentId, boolean childForeground, SubAgentRunner runner) {
        return new ToolContext(sessionId, childAgentId, depth + 1, childForeground,
                config, events, tasks, registry, new AtomicBoolean(false), runner);
    }
}

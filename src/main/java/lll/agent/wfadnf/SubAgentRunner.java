package lll.agent.wfadnf;

import java.util.List;
import java.util.concurrent.Callable;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * 子代理调度，对应设计图 ④。
 *
 * <p>核心是两件事：
 * <ul>
 *   <li>并行上限 —— 满了就进“待启动任务列表”，池子本身用有界队列实现这个语义。</li>
 *   <li>前台 / 后台 —— 前台子代理的结果直接当工具结果回给主代理；
 *       后台子代理先拿到 taskUid，结果落进 TaskStore 等主代理来查。</li>
 * </ul>
 */
public final class SubAgentRunner {

    /** 派一个子代理时给的东西。 */
    public static final class Spec {
        public final String name;
        public final String prompt;
        public final boolean foreground;
        public final int maxSteps;

        public Spec(String name, String prompt, boolean foreground, int maxSteps) {
            this.name = name;
            this.prompt = prompt;
            this.foreground = foreground;
            this.maxSteps = maxSteps;
        }
    }

    /** 后台子代理跑完后往主代理的收件箱里投递。 */
    public interface Sink {
        /** @return true 表示回传成功 */
        boolean offer(String sessionId, String agentId, String uid, RunResult result);
    }

    private final AgentConfig config;
    private final LlmClient llm;
    private final ToolRegistry registry;
    private final ApprovalGateway approvals;
    private final EventListener events;
    private final TaskStore tasks;
    private final ResultDelivery delivery;
    private final ThreadPoolExecutor pool;
    private final AtomicInteger seq = new AtomicInteger(1);
    private volatile Sink sink;

    public SubAgentRunner(AgentConfig config, LlmClient llm, ToolRegistry registry,
                          ApprovalGateway approvals, EventListener events,
                          TaskStore tasks, ResultDelivery delivery) {
        this.config = config;
        this.llm = llm;
        this.registry = registry;
        this.approvals = approvals;
        this.events = events;
        this.tasks = tasks;
        this.delivery = delivery;
        int limit = Math.max(1, config.maxSubAgentParallelism);
        this.pool = new ThreadPoolExecutor(limit, limit, 30L, TimeUnit.SECONDS,
                new LinkedBlockingQueue<Runnable>(), r -> {
            Thread t = new Thread(r, "agent-sub-" + seq.getAndIncrement());
            t.setDaemon(true);
            return t;
        });
    }

    public void sink(Sink s) {
        this.sink = s;
    }

    public int activeCount() {
        return pool.getActiveCount();
    }

    public int queuedCount() {
        return pool.getQueue().size();
    }

    /** 是否已经顶到并行上限（对应设计图 ④ 的判定框）。 */
    public boolean atParallelLimit() {
        return pool.getActiveCount() >= config.maxSubAgentParallelism;
    }

    /**
     * 前台子代理：阻塞等结果。
     *
     * @return 子代理的 RunResult；超出嵌套上限时返回 null 并说明原因
     */
    public RunResult runForeground(ToolContext parent, Spec spec) {
        String agentId = "sub-" + seq.getAndIncrement();
        if (parent.depth + 1 >= config.maxAgentDepth) {
            events.onEvent("subagent.depth", "拒绝派发，已达嵌套上限 " + config.maxAgentDepth);
            return RunResult.error(parent.sessionId, agentId,
                    "已达到子代理嵌套上限 " + config.maxAgentDepth + "，不能再往下派", 0, 0, Usage.EMPTY,
                    java.util.Collections.<Message>emptyList());
        }

        String uid = tasks.nextUid("sub");
        TaskRecord rec = tasks.create(uid, TaskRecord.Kind.SUB_AGENT, TaskRecord.Mode.LINEAR,
                parent.sessionId, parent.agentId, spec.name);
        rec.state(TaskRecord.State.RUNNING);

        AgentLoop child = childLoop(parent, agentId);
        try {
            RunResult r = child.run(spec.prompt);
            rec.result(r.output);
            rec.state(TaskRecord.State.DELIVERED);
            rec.markDone();
            events.onEvent("subagent.done", agentId + " " + r.status);
            return r;
        } catch (Exception e) {
            rec.fail(String.valueOf(e.getMessage() == null ? e : e.getMessage()));
            events.onEvent("subagent.error", agentId + " " + e);
            return RunResult.error(parent.sessionId, agentId, String.valueOf(e), 0, 0, Usage.EMPTY,
                    java.util.Collections.<Message>emptyList());
        } finally {
            // 子代理自己也有线程池，跑完必须收，不然派几次就攒一堆空转线程
            child.shutdown();
        }
    }

    /** 后台子代理：立刻返回 taskUid，跑完投递到主代理收件箱。 */
    public String runBackground(final ToolContext parent, final Spec spec) {
        String agentId = "sub-" + seq.getAndIncrement();
        if (parent.depth + 1 >= config.maxAgentDepth) {
            throw new IllegalStateException("已达到子代理嵌套上限 " + config.maxAgentDepth);
        }

        final String uid = tasks.nextUid("sub");
        final TaskRecord rec = tasks.create(uid, TaskRecord.Kind.SUB_AGENT, TaskRecord.Mode.LINEAR,
                parent.sessionId, parent.agentId, spec.name);

        pool.submit(new Runnable() {
            @Override
            public void run() {
                rec.state(TaskRecord.State.RUNNING);
                AgentLoop child = null;
                try {
                    child = childLoop(parent, agentId);
                    RunResult r = child.run(spec.prompt);
                    rec.result(r.output);
                    // 尝试回传
                    boolean delivered = sink != null
                            && sink.offer(parent.sessionId, agentId, uid, r);
                    if (delivered) {
                        rec.state(TaskRecord.State.DELIVERED);
                        rec.note("回传成功");
                    } else {
                        rec.note("回传失败，结果留在任务记录里等主代理查询");
                    }
                    rec.markDone();
                } catch (Exception e) {
                    rec.fail(String.valueOf(e.getMessage() == null ? e : e.getMessage()));
                    events.onEvent("subagent.error", agentId + " " + e);
                } finally {
                    if (child != null) {
                        child.shutdown();
                    }
                }
            }
        });
        events.onEvent("subagent.dispatch", agentId + " uid=" + uid);
        return uid;
    }

    private AgentLoop childLoop(ToolContext parent, String agentId) {
        AgentConfig childConfig = AgentConfig.builder()
                .maxSteps(Math.min(config.maxSteps, 8))
                .maxToolParallelism(config.maxToolParallelism)
                .maxSubAgentParallelism(config.maxSubAgentParallelism)
                .maxAgentDepth(config.maxAgentDepth)
                .maxRetries(config.maxRetries)
                .deliveryMaxAttempts(config.deliveryMaxAttempts)
                .contextTokenLimit(config.contextTokenLimit)
                .autoCompact(config.autoCompact)
                .keepRecentMessages(config.keepRecentMessages)
                .toolTimeoutMillis(config.toolTimeoutMillis)
                .subAgentTimeoutMillis(config.subAgentTimeoutMillis)
                .model(config.model)
                .build();

        AgentLoop loop = new AgentLoop(childConfig, llm, registry, approvals, events,
                tasks, delivery, parent.sessionId, agentId, parent.depth + 1, parent.foreground);
        return loop;
    }

    public void shutdown() {
        pool.shutdownNow();
    }

    /** 供测试看池子状态。 */
    public ExecutorService executor() {
        return pool;
    }

    /** 前台子代理的 Future 版本，留给需要自定义超时的调用方。 */
    public Future<RunResult> submitForeground(final ToolContext parent, final Spec spec) {
        return pool.submit(new Callable<RunResult>() {
            @Override
            public RunResult call() {
                return runForeground(parent, spec);
            }
        });
    }

    public List<String> poolStats() {
        java.util.List<String> s = new java.util.ArrayList<String>();
        s.add("active=" + pool.getActiveCount());
        s.add("queued=" + pool.getQueue().size());
        s.add("limit=" + config.maxSubAgentParallelism);
        return s;
    }
}

package lll.agent.wfadnf;

import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.Callable;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * 工具执行器：把一批 ToolCall 按并行上限铺开跑。
 *
 * <p>对应设计图 ① 的这条线：
 * 工具请求 → 是否达到工具并行上限 → 待启动任务列表 → 工具是否存在
 * → 是否有工具审批 → 审批是否通过 → 工具运行。
 *
 * <p>关键点：即使并行上限是 1，工具也永远在别的线程上跑，
 * 主循环线程只负责等，这样中止信号随时能打断。
 */
public final class ToolDispatcher {

    private final ToolRegistry registry;
    private final ApprovalGateway approvals;
    private final EventListener events;
    private final AgentConfig config;
    private final ExecutorService pool;
    private final AtomicInteger threadSeq = new AtomicInteger(1);

    public ToolDispatcher(ToolRegistry registry, ApprovalGateway approvals,
                          EventListener events, AgentConfig config) {
        this.registry = registry;
        this.approvals = approvals;
        this.events = events;
        this.config = config;
        this.pool = Executors.newCachedThreadPool(r -> {
            Thread t = new Thread(r, "agent-tool-" + threadSeq.getAndIncrement());
            t.setDaemon(true);
            return t;
        });
    }

    /**
     * 执行一批调用，结果顺序与输入一致。
     *
     * <p>分批逻辑就是“并行上限”：先把前 N 个扔进去，跑完一个补一个。
     */
    public List<ToolResult> executeBatch(ToolContext ctx, List<ToolCall> calls) {
        List<ToolResult> results = new ArrayList<ToolResult>();
        if (calls == null || calls.isEmpty()) {
            return results;
        }

        int limit = Math.max(1, config.maxToolParallelism);
        List<Future<ToolResult>> running = new ArrayList<Future<ToolResult>>();
        List<ToolCall> inFlight = new ArrayList<ToolCall>();
        int next = 0;

        // 先灌满并行窗口
        while (next < calls.size() && running.size() < limit) {
            ToolCall c = calls.get(next++);
            inFlight.add(c);
            running.add(submit(ctx, c));
        }

        // 队列里还有就等一个完成的再补一个（对应“待启动任务列表”）
        while (!running.isEmpty()) {
            Future<ToolResult> f = running.remove(0);
            ToolCall c = inFlight.remove(0);
            results.add(await(ctx, f, c));
            if (next < calls.size() && !ctx.isAborted()) {
                ToolCall n = calls.get(next++);
                inFlight.add(n);
                running.add(submit(ctx, n));
            }
        }

        // 中止后剩下的调用补一条中止回执，保证消息序列完整
        while (next < calls.size()) {
            ToolCall c = calls.get(next++);
            results.add(ToolResult.err(c.id, c.name, "aborted before execution"));
        }
        return results;
    }

    private Future<ToolResult> submit(final ToolContext ctx, final ToolCall call) {
        return pool.submit(new Callable<ToolResult>() {
            @Override
            public ToolResult call() {
                return executeOne(ctx, call);
            }
        });
    }

    private ToolResult await(ToolContext ctx, Future<ToolResult> f, ToolCall call) {
        try {
            return f.get(config.toolTimeoutMillis, TimeUnit.MILLISECONDS);
        } catch (TimeoutException e) {
            f.cancel(true);
            events.onEvent("tool.timeout", call.name);
            // 必须用原 call.id 回填，否则消息序列配不上
            return ToolResult.err(call.id, call.name, "工具执行超时 " + config.toolTimeoutMillis + "ms");
        } catch (InterruptedException e) {
            f.cancel(true);
            Thread.currentThread().interrupt();
            return ToolResult.err(call.id, call.name, "工具执行被中断");
        } catch (Exception e) {
            Throwable cause = e.getCause() == null ? e : e.getCause();
            return ToolResult.err(call.id, call.name, "工具执行异常: " + cause);
        }
    }

    /** 单个调用：存在性 → 审批 → 运行 → 错误归一。 */
    public ToolResult executeOne(ToolContext ctx, ToolCall call) {
        events.onEvent("tool.request", call.name + " " + Json.write(call.arguments));

        if (ctx.isAborted()) {
            return ToolResult.err(call.id, call.name, "aborted");
        }

        // 工具是否存在
        Tool tool = registry.get(call.name);
        if (tool == null) {
            events.onEvent("tool.missing", call.name);
            return ToolResult.err(call.id, call.name,
                    "工具不存在: " + call.name + "；可用工具: " + String.join(", ", registry.names()));
        }

        if (!call.argumentsValid()) {
            return ToolResult.err(call.id, call.name,
                    "参数不是合法 JSON: " + call.rawArguments + "；请重新给出符合 schema 的参数");
        }

        // 是否有工具审批 → 审批是否通过
        if (tool.requiresApproval()) {
            Approval.Request req = new Approval.Request(ctx.agentId, ctx.depth, ctx.foreground,
                    call.name, call.arguments);
            Approval.Decision d = approvals.decide(req);
            if (d != Approval.Decision.APPROVED) {
                events.onEvent("tool.denied", call.name);
                return ToolResult.err(call.id, call.name, "审批未通过，工具 " + call.name + " 未执行");
            }
        }

        // 工具运行
        try {
            ToolResult r = tool.execute(ctx, call);
            if (r == null) {
                return ToolResult.err(call.id, call.name, "工具返回了 null");
            }
            events.onEvent("tool.result", call.name + (r.error ? " (error)" : " (ok)"));
            return r;
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            return ToolResult.err(call.id, call.name, "工具执行被中断");
        } catch (Exception e) {
            // 工具错误，对应设计图 ① 的“主代理工具错误”
            events.onEvent("tool.error", call.name + ": " + e);
            return ToolResult.err(call.id, call.name, String.valueOf(e.getMessage() == null ? e.toString() : e.getMessage()));
        }
    }

    public void shutdown() {
        pool.shutdownNow();
    }
}

package lll.agent.wfadnf;

import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * 主代理循环，对应设计图 ①。
 *
 * <p>一轮的形状：
 * <pre>
 *   模型 → 有工具请求？ ──否──→ 流式收尾 → 回传 → 结束
 *            │是
 *            ↓
 *        并行上限 → 存在性 → 审批 → 运行 → 工具结果 → 回到模型
 * </pre>
 *
 * <p>失败时走 ⑤ 的重试判定；上下文超门限时走 ⑥ 的压缩。
 */
public final class AgentLoop {

    private final AgentConfig config;
    private final LlmClient llm;
    private final ToolRegistry registry;
    private final ApprovalGateway approvals;
    private final EventListener events;
    private final TaskStore tasks;
    private final ResultDelivery delivery;
    private final TaskDelivery taskDelivery;
    private final ContextCompactor compactor;
    private final ToolDispatcher dispatcher;
    private final SubAgentRunner subAgents;
    private final RetryPolicy retryPolicy;

    private final String sessionId;
    private final String agentId;
    private final int depth;
    private final boolean foreground;

    private final List<Message> messages = new ArrayList<Message>();
    private final AtomicBoolean aborted = new AtomicBoolean(false);
    private volatile boolean closed;
    /** 后台任务跑完的结果先落这儿，下一轮开头注入对话。 */
    private final ConcurrentLinkedQueue<String> inbox = new ConcurrentLinkedQueue<String>();
    private final ConcurrentLinkedQueue<TaskRecord> taskInbox = new ConcurrentLinkedQueue<TaskRecord>();

    private volatile Usage lastUsage = Usage.EMPTY;
    /** 累计被批准的重试次数，RunResult 里对外报告用。 */
    private volatile int retriesTotal = 0;

    public AgentLoop(AgentConfig config, LlmClient llm, ToolRegistry registry,
                     ApprovalGateway approvals, EventListener events, TaskStore tasks,
                     ResultDelivery delivery, String sessionId) {
        this(config, llm, registry, approvals, events, tasks, delivery,
                sessionId, "main", 0, true);
    }

    public AgentLoop(AgentConfig config, LlmClient llm, ToolRegistry registry,
                     ApprovalGateway approvals, EventListener events, TaskStore tasks,
                     ResultDelivery delivery, String sessionId, String agentId,
                     int depth, boolean foreground) {
        this.config = config;
        this.llm = llm;
        this.registry = registry;
        this.approvals = approvals;
        this.events = events == null ? EventListener.NOOP : events;
        this.tasks = tasks;
        this.delivery = delivery == null ? ResultDelivery.toStdout() : delivery;
        this.sessionId = sessionId;
        this.agentId = agentId;
        this.depth = depth;
        this.foreground = foreground;
        this.compactor = new ContextCompactor(config);
        this.dispatcher = new ToolDispatcher(registry, approvals, this.events, config);
        this.retryPolicy = new RetryPolicy(config.maxRetries, config.contextTokenLimit);
        this.subAgents = new SubAgentRunner(config, llm, registry, approvals, this.events, tasks, this.delivery);
        this.subAgents.sink(new SubAgentRunner.Sink() {
            @Override
            public boolean offer(String sid, String aid, String uid, RunResult result) {
                if (aborted.get()) {
                    return false;
                }
                // 回传成功 = 进了主代理收件箱，下一轮会作为系统消息注入
                inbox.add("[后台任务完成] uid=" + uid + " agent=" + aid
                        + " status=" + result.status + "\n" + result.output);
                return true;
            }
        });
        this.taskDelivery = new TaskDelivery() {
            @Override
            public boolean deliver(TaskRecord task) {
                synchronized (taskInbox) {
                    if (aborted.get() || closed) {
                        return false;
                    }
                    // 由执行终态直接触发；入队不等于主代理已经消费。
                    task.deliveryQueued();
                    taskInbox.add(task);
                    return true;
                }
            }

            @Override
            public boolean awaitsConsumption() {
                return true;
            }
        };
    }

    public AgentLoop systemPrompt(String text) {
        if (text != null && !text.isEmpty()) {
            messages.add(0, Message.system(text));
        }
        return this;
    }

    public List<Message> messages() {
        return messages;
    }

    public String sessionId() {
        return sessionId;
    }

    public String agentId() {
        return agentId;
    }

    public int depth() {
        return depth;
    }

    /** 中止循环。任何等待点都会看到这个标志。 */
    public void abort() {
        aborted.set(true);
        events.onEvent("loop.abort", agentId);
    }

    public boolean isAborted() {
        return aborted.get();
    }

    public SubAgentRunner subAgents() {
        return subAgents;
    }

    // ------------------------------------------------------------------- run

    /** 跑一轮完整对话。 */
    public RunResult run(String userInput) {
        if (userInput != null && !userInput.isEmpty()) {
            messages.add(Message.user(userInput));
        }
        return loop();
    }

    private RunResult loop() {
        int steps = 0;
        Usage totalUsage = Usage.EMPTY;
        String lastText = "";

        while (steps < config.maxSteps) {
            if (aborted.get()) {
                events.onEvent("loop.aborted", "user aborted at step " + steps);
                return RunResult.aborted(sessionId, agentId, messages);
            }

            drainInbox();
            steps++;
            events.onEvent("loop.step", "step " + steps + " agent=" + agentId);

            // ---- 调模型（含 ⑤ 重试判定） ----
            LlmClient.Reply reply = callModel();
            if (reply == null) {
                return RunResult.aborted(sessionId, agentId, messages);
            }
            totalUsage = totalUsage.plus(reply.usage);
            lastUsage = reply.usage;

            if (!reply.isOk()) {
                String why = "模型调用失败: " + reply.failure + " " + reply.message.content;
                events.onEvent("loop.modelError", why);
                // 错误也要回传给用户（对应“主代理运行错误 → 用户”）
                RunResult err = RunResult.error(sessionId, agentId, why, steps,
                        retriesTotal, totalUsage, messages);
                deliverWithRetry(err);
                return err;
            }

            // ---- ⑥ 上下文门限检查 ----
            // “有正在运行的前台任务”指别的活（子代理），不是我自己这一轮
            ContextCompactor.Plan plan = compactor.plan(messages, lastUsage, subAgents.activeCount() > 0);
            if (plan.overLimit) {
                events.onEvent("context.limit", plan.note);
                if (plan.shouldCompact) {
                    List<Message> compacted = plan.compacted;
                    messages.clear();
                    messages.addAll(compacted);
                    events.onEvent("context.compacted", "压缩后 " + messages.size() + " 条消息");
                }
            }

            Message assistant = reply.message;
            messages.add(assistant);

            // ---- 流式结尾 / 没有工具请求 → 收尾 ----
            if (!assistant.hasToolCalls()) {
                lastText = assistant.content == null ? "" : assistant.content;
                events.onEvent("loop.finish", "无工具请求，正常结束");
                RunResult result = RunResult.completed(sessionId, agentId, lastText, steps,
                        retriesTotal, totalUsage, messages);
                deliverWithRetry(result);
                return result;
            }

            // ---- 工具请求 → 并行上限 → 存在性 → 审批 → 运行 ----
            List<ToolCall> calls = assistant.toolCalls;
            events.onEvent("loop.toolCalls", calls.size() + " 个工具请求，并行上限 " + config.maxToolParallelism);

            ToolContext ctx = new ToolContext(sessionId, agentId, depth, foreground, config,
                    events, tasks, registry, aborted, subAgents, taskDelivery);
            List<ToolResult> results = dispatcher.executeBatch(ctx, calls);

            for (ToolResult r : results) {
                // 工具结果必须逐个配对回填，否则下一轮模型会报消息序列不合法
                messages.add(Message.tool(r.callId, r.name, r.render()));
            }

            // 工具错误时也要看能不能重试（对应 ① 的“工具错误 → 尝试回传”）
            boolean anyError = false;
            for (ToolResult r : results) {
                if (r.error) {
                    anyError = true;
                    break;
                }
            }
            if (anyError && !retryPolicy.canRetry(ContextCompactor.estimateTokens(messages))) {
                events.onEvent("loop.toolRetry", "工具连续失败且不可重试");
            }
        }

        events.onEvent("loop.maxSteps", "达到最大步数 " + config.maxSteps);
        RunResult result = RunResult.maxSteps(sessionId, agentId, lastText, steps,
                retriesTotal, totalUsage, messages);
        deliverWithRetry(result);
        return result;
    }

    /** 调模型 + 重试判定。返回 null 表示被中止。 */
    private LlmClient.Reply callModel() {
        List<Object> tools = registry.toWire();
        int overflowCompactions = 0;
        while (true) {
            if (aborted.get()) {
                return null;
            }
            LlmClient.Reply reply;
            try {
                reply = llm.complete(messages, tools, config);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return null;
            } catch (Exception e) {
                events.onEvent("loop.modelException", String.valueOf(e));
                reply = LlmClient.Reply.fail(LlmClient.Failure.TRANSIENT, String.valueOf(e));
            }

            if (reply.isOk()) {
                retryPolicy.reset(); // 回传成功 → 重试次数清零
                return reply;
            }

            if (reply.failure == LlmClient.Failure.FATAL) {
                retryPolicy.lockProvider("提供商锁定: " + reply.message.content);
                events.onEvent("loop.providerLocked", reply.message.content);
                return reply;
            }

            // 超长先压缩再试，但最多压两次，否则压缩完还是超长就会无限转
            if (reply.failure == LlmClient.Failure.CONTEXT_OVERFLOW
                    && config.autoCompact && overflowCompactions < 2) {
                overflowCompactions++;
                List<Message> compacted = compactor.compact(messages);
                messages.clear();
                messages.addAll(compacted);
                events.onEvent("context.overflowCompact",
                        "上下文超长，第 " + overflowCompactions + " 次压缩后重试");
                continue;
            }

            RetryPolicy.Verdict v = retryPolicy.evaluate(ContextCompactor.estimateTokens(messages));
            events.onEvent("loop.retry", v.toString());
            if (!v.retry) {
                return reply;
            }
            retriesTotal++;
            backoff(v.attempt);
        }
    }

    private void backoff(int attempt) {
        long ms = Math.min(4000L, 200L * (1L << Math.min(attempt, 4)));
        try {
            Thread.sleep(ms);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    /** 把后台任务投递进来的结果注入对话。 */
    private void drainInbox() {
        String item;
        while ((item = inbox.poll()) != null) {
            messages.add(Message.system(item));
            events.onEvent("loop.inbox", "注入后台结果");
        }
        TaskRecord task;
        while ((task = taskInbox.poll()) != null) {
            String text = "[后台任务完成] uid=" + task.uid + " agent=" + task.parentAgentId
                    + " status=" + task.state() + "\n" + task.result();
            if (task.error() != null) {
                text += "\n错误: " + task.error();
            }
            messages.add(Message.system(text));
            task.markDelivered();
            events.onEvent("loop.inbox", "注入后台线性任务结果 " + task.uid);
        }
        // 主代理顺手收一下积压的后台子代理审批
        List<Approval.Request> pending = approvals.drainInbox();
        for (Approval.Request req : pending) {
            events.onEvent("approval.pending", "待主代理处理: " + req.toolName);
        }
    }

    /** 尝试回传，失败按次数重试；全失败就标成运行错误。 */
    private void deliverWithRetry(RunResult result) {
        int attempts = Math.max(1, config.deliveryMaxAttempts);
        for (int i = 1; i <= attempts; i++) {
            try {
                if (delivery.deliver(sessionId, result)) {
                    events.onEvent("delivery.ok", "第 " + i + " 次回传成功");
                    return;
                }
                events.onEvent("delivery.fail", "第 " + i + " 次回传返回 false");
            } catch (Exception e) {
                events.onEvent("delivery.fail", "第 " + i + " 次回传异常: " + e);
            }
            if (i < attempts) {
                backoff(i);
            }
        }
        events.onEvent("delivery.exhausted", "回传失败，已放弃");
    }

    public void shutdown() {
        synchronized (taskInbox) {
            closed = true;
            TaskRecord task;
            while ((task = taskInbox.poll()) != null) {
                task.deliveryPending("主代理已关闭，未接收的最终结果保留供 query_task 查询");
            }
        }
        dispatcher.shutdown();
        subAgents.shutdown();
    }
}

package lll.agent.wfadnf;

import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;

import lll.agent.wfadnf.tools.BackgroundTaskTool;
import lll.agent.wfadnf.tools.CalculatorTool;
import lll.agent.wfadnf.tools.EchoTool;
import lll.agent.wfadnf.tools.QueryTaskTool;
import lll.agent.wfadnf.tools.SleepTool;
import lll.agent.wfadnf.tools.SubAgentTool;

/**
 * 零依赖自测。不引 JUnit，因为 Termux / Android 上装依赖比编译本身还麻烦。
 *
 * <pre>
 *   javac -d out $(find src -name '*.java')
 *   java -cp out lll.agent.wfadnf.SelfTest
 * </pre>
 *
 * <p>退出码 0 全过，1 有失败。
 */
public final class SelfTest {

    private static int passed = 0;
    private static final List<String> failures = new ArrayList<String>();

    public static void main(String[] args) throws Exception {
        System.out.println("=== Agent Loop self test ===");

        testJson();
        testMessageWire();
        testToolCallParse();
        testParallelLimit();
        testMissingTool();
        testApprovalDenied();
        testRetryThenSuccess();
        testProviderLocked();
        testMaxSteps();
        testAbort();
        testContextCompact();
        testRetryPolicyMatrix();
        testSubAgentForeground();
        testSubAgentDepthLimit();
        testBackgroundTask();
        testLinearBackgroundSuccess();
        testLinearBackgroundRetry();
        testLinearBackgroundExhausted();
        testLinearBackgroundNoDelivery();
        testLinearBackgroundCancelled();
        testLinearBackgroundFailed();
        testLinearBackgroundInterruptedDelivery();
        testLinearBackgroundDeliveryObserverFailure();
        testBackgroundPollCompatibility();
        testBackgroundInvalidMode();
        testBackgroundDispatchRejected();
        testLinearInboxLifecycle();
        testQueryOtherSessions();
        testDeliveryRetry();
        testApprovalInbox();

        System.out.println();
        System.out.println("passed: " + passed + "  failed: " + failures.size());
        if (!failures.isEmpty()) {
            for (String f : failures) {
                System.out.println("  FAIL " + f);
            }
            System.exit(1);
        }
        System.out.println("ALL GREEN");
    }

    // ------------------------------------------------------------------ 断言

    private static void check(String name, boolean cond) {
        if (cond) {
            passed++;
            System.out.println("  ok   " + name);
        } else {
            failures.add(name);
            System.out.println("  FAIL " + name);
        }
    }

    private static void checkEq(String name, Object expected, Object actual) {
        boolean same = expected == null ? actual == null : expected.equals(actual);
        if (!same) {
            name = name + " (expected=" + expected + " actual=" + actual + ")";
        }
        check(name, same);
    }

    // ------------------------------------------------------------------ Json

    private static void testJson() {
        Map<String, Object> o = Json.parseObject("{\"a\":1,\"b\":[1,2.5,\"x\"],\"c\":{\"d\":true,\"e\":null}}");
        checkEq("json int", 1L, o.get("a"));
        checkEq("json array size", 3, Json.asList(o.get("b")).size());
        checkEq("json double", 2.5, Json.asList(o.get("b")).get(1));
        checkEq("json nested bool", Boolean.TRUE, Json.asMap(o.get("c")).get("d"));
        check("json nested null", Json.asMap(o.get("c")).get("e") == null);

        String round = Json.write(o);
        Map<String, Object> back = Json.parseObject(round);
        checkEq("json roundtrip", Json.write(o), Json.write(back));

        // 转义
        String tricky = "引号\" 反斜杠\\ 换行\n 制表\t 中文";
        checkEq("json escape roundtrip", tricky,
                Json.parseObject(Json.write(Json.obj("k", tricky))).get("k"));

        // 坏 JSON 要抛
        boolean threw = false;
        try {
            Json.parse("{bad}");
        } catch (Json.JsonException e) {
            threw = true;
        }
        check("json rejects malformed", threw);

        checkEq("json integer helper", 42, Json.integer(Json.obj("n", 42L), "n", 0));
        checkEq("json bool helper", true, Json.bool(Json.obj("b", true), "b", false));
    }

    private static void testMessageWire() {
        Message m = Message.assistant("hello", java.util.Arrays.asList(
                ToolCall.of("id1", "calc", Json.obj("expression", "1+1"))));
        Map<String, Object> wire = m.toWire();
        checkEq("wire role", "assistant", wire.get("role"));
        checkEq("wire tool_calls", 1, Json.asList(wire.get("tool_calls")).size());

        Message back = Message.fromWire(wire);
        checkEq("wire roundtrip calls", 1, back.toolCalls.size());
        checkEq("wire roundtrip name", "calc", back.toolCalls.get(0).name);

        Message tool = Message.tool("id1", "calc", "OK: 2");
        checkEq("tool msg id", "id1", tool.toWire().get("tool_call_id"));
    }

    private static void testToolCallParse() {
        ToolCall c = ToolCall.parse("x", "calc", "{\"expression\":\"2*3\"}");
        check("toolcall valid", c.argumentsValid());
        checkEq("toolcall arg", "2*3", Json.string(c.arguments, "expression", ""));

        ToolCall bad = ToolCall.parse("y", "calc", "{oops");
        check("toolcall invalid detected", !bad.argumentsValid());
        checkEq("toolcall invalid keeps raw", "{oops", bad.rawArguments);

        ToolCall empty = ToolCall.parse("z", "calc", "");
        check("toolcall empty is valid", empty.argumentsValid());
    }

    // ------------------------------------------------------------- 并行上限

    private static void testParallelLimit() {
        for (int limit : new int[]{4, 1}) {
            ToolRegistry registry = new ToolRegistry().register(new SleepTool(3000));
            ScriptedLlmClient llm = new ScriptedLlmClient()
                    .thenCall("go",
                            ToolCall.of("a", "sleep", Json.obj("millis", 200)),
                            ToolCall.of("b", "sleep", Json.obj("millis", 200)),
                            ToolCall.of("c", "sleep", Json.obj("millis", 200)),
                            ToolCall.of("d", "sleep", Json.obj("millis", 200)))
                    .thenSay("done");

            AgentConfig cfg = AgentConfig.builder().maxToolParallelism(limit).build();
            AgentLoop loop = loop(llm, registry, cfg, "par" + limit, null);
            long t0 = System.currentTimeMillis();
            RunResult r = loop.run("go");
            long cost = System.currentTimeMillis() - t0;
            loop.shutdown();

            checkEq("parallel " + limit + " completed", RunResult.Status.COMPLETED, r.status);
            if (limit == 4) {
                check("parallel 4 is fast (" + cost + "ms < 600ms)", cost < 600);
            } else {
                check("parallel 1 is slow (" + cost + "ms >= 750ms)", cost >= 750);
            }
        }
    }

    private static void testMissingTool() {
        ToolRegistry registry = new ToolRegistry().register(new EchoTool());
        ScriptedLlmClient llm = new ScriptedLlmClient()
                .thenCall("我要不存在的工具", ToolCall.of("m1", "no_such_tool", Json.obj()))
                .thenSay("那我换个办法。");
        AgentLoop loop = loop(llm, registry, AgentConfig.defaults(), "missing", null);
        RunResult r = loop.run("用不存在的工具");
        loop.shutdown();

        boolean sawError = false;
        for (Message m : r.messages) {
            if (m.role == Message.Role.TOOL && m.content != null && m.content.contains("工具不存在")) {
                sawError = true;
            }
        }
        check("missing tool reported to model", sawError);
        checkEq("missing tool still finishes", RunResult.Status.COMPLETED, r.status);
    }

    // ------------------------------------------------------------------ 审批

    private static void testApprovalDenied() {
        ToolRegistry registry = new ToolRegistry().register(new NeedsApprovalTool());
        final AtomicInteger asked = new AtomicInteger(0);

        ApprovalGateway gw = ApprovalGateway.builder()
                .userHandler(request -> {
                    asked.incrementAndGet();
                    return Approval.Decision.DENIED;
                })
                .build();

        ScriptedLlmClient llm = new ScriptedLlmClient()
                .thenCall("删", ToolCall.of("x1", "guarded", Json.obj("v", "1")))
                .thenSay("好，不删。");

        AgentLoop loop = new AgentLoop(AgentConfig.defaults(), llm, registry, gw,
                EventListener.NOOP, new TaskStore(), okDelivery(), "appr");
        RunResult r = loop.run("删一下");
        loop.shutdown();

        checkEq("approval asked once", 1, asked.get());
        boolean denied = false;
        for (Message m : r.messages) {
            if (m.role == Message.Role.TOOL && m.content != null && m.content.contains("审批未通过")) {
                denied = true;
            }
        }
        check("approval denial reaches model", denied);
        checkEq("guarded tool never executed", 0, NeedsApprovalTool.executed.get());
    }

    private static void testApprovalInbox() {
        ApprovalGateway gw = ApprovalGateway.builder()
                .subAgentPolicy(ApprovalGateway.SubAgentPolicy.MAIN_AGENT)
                .mainAgentHandler(request -> null) // 主代理审不了
                .userHandler(request -> Approval.Decision.APPROVED)
                .build();

        // 后台子代理的审批进队列
        Approval.Request bg = new Approval.Request("sub-1", 1, false, "guarded", Json.obj());
        Approval.Decision d = gw.decide(bg);
        checkEq("background approval queued → denied", Approval.Decision.DENIED, d);
        checkEq("approval inbox size", 1, gw.drainInbox().size());
        checkEq("approval inbox drained", 0, gw.pendingApprovals());

        // 前台子代理 → 主代理审不了 → 回退用户
        Approval.Request fg = new Approval.Request("sub-2", 1, true, "guarded", Json.obj());
        checkEq("foreground falls back to user", Approval.Decision.APPROVED, gw.decide(fg));
    }

    // ------------------------------------------------------------------ 重试

    private static void testRetryThenSuccess() {
        ToolRegistry registry = new ToolRegistry().register(new EchoTool());
        ScriptedLlmClient llm = new ScriptedLlmClient()
                .thenFail(LlmClient.Failure.TRANSIENT)
                .thenFail(LlmClient.Failure.RATE_LIMIT)
                .thenSay("第三次成功");

        AgentConfig cfg = AgentConfig.builder().maxRetries(5).build();
        AgentLoop loop = loop(llm, registry, cfg, "retry", null);
        RunResult r = loop.run("试试");
        loop.shutdown();

        checkEq("retry eventually completes", RunResult.Status.COMPLETED, r.status);
        checkEq("retry model call count", 3, llm.callCount());
        check("retry counter positive", r.retries >= 1);
    }

    private static void testProviderLocked() {
        ToolRegistry registry = new ToolRegistry().register(new EchoTool());
        ScriptedLlmClient llm = new ScriptedLlmClient()
                .thenFail(LlmClient.Failure.FATAL)
                .thenSay("不该到这");

        AgentLoop loop = loop(llm, registry, AgentConfig.defaults(), "lock", null);
        RunResult r = loop.run("鉴权挂了");
        loop.shutdown();

        checkEq("fatal → error status", RunResult.Status.ERROR, r.status);
        checkEq("fatal → no retry", 1, llm.callCount());
    }

    private static void testMaxSteps() {
        // 永远要工具，永远不收敛
        ToolRegistry registry = new ToolRegistry().register(new EchoTool());
        ScriptedLlmClient llm = new ScriptedLlmClient();
        for (int i = 0; i < 50; i++) {
            llm.thenCall("继续", ToolCall.of("t" + i, "echo", Json.obj("text", "x")));
        }

        AgentConfig cfg = AgentConfig.builder().maxSteps(3).build();
        AgentLoop loop = loop(llm, registry, cfg, "maxsteps", null);
        RunResult r = loop.run("无限工具");
        loop.shutdown();

        checkEq("max steps status", RunResult.Status.MAX_STEPS, r.status);
        checkEq("max steps count", 3, r.steps);
    }

    private static void testAbort() throws Exception {
        ToolRegistry registry = new ToolRegistry().register(new SleepTool(5000));
        final ScriptedLlmClient llm = new ScriptedLlmClient()
                .thenCall("慢活", ToolCall.of("s1", "sleep", Json.obj("millis", 2000)))
                .thenSay("不该到这");

        final AgentLoop loop = loop(llm, registry, AgentConfig.defaults(), "abort", null);
        Thread t = new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    Thread.sleep(150);
                } catch (InterruptedException ignored) {
                }
                loop.abort();
            }
        });
        t.setDaemon(true);
        t.start();

        RunResult r = loop.run("跑个慢的然后中止");
        loop.shutdown();
        checkEq("abort status", RunResult.Status.ABORTED, r.status);
    }

    // -------------------------------------------------------------- 上下文

    private static void testContextCompact() {
        ContextCompactor c = new ContextCompactor(
                AgentConfig.builder().contextTokenLimit(500).keepRecentMessages(4).build());

        List<Message> msgs = new ArrayList<Message>();
        msgs.add(Message.system("系统提示"));
        for (int i = 0; i < 30; i++) {
            msgs.add(Message.user("第 " + i + " 条用户消息，内容要够长才能撑起 token 数。" + pad(40)));
            msgs.add(Message.assistant("第 " + i + " 条回复"));
        }

        ContextCompactor.Plan plan = c.plan(msgs, new Usage(9999, 0), false);
        check("compact triggered", plan.overLimit && plan.shouldCompact);
        check("compacted smaller", plan.compacted.size() < msgs.size());
        checkEq("compacted keeps system", Message.Role.SYSTEM, plan.compacted.get(0).role);
        check("compacted has summary", plan.compacted.get(1).content.contains("历史摘要"));

        // 有前台任务时不压
        ContextCompactor.Plan blocked = c.plan(msgs, new Usage(9999, 0), true);
        check("compact blocked by foreground", blocked.overLimit && !blocked.shouldCompact && blocked.blockedByForeground);

        // 没超限就不动
        ContextCompactor.Plan fine = c.plan(msgs.subList(0, 2), new Usage(10, 10), false);
        check("no compact under limit", !fine.overLimit);
    }

    private static void testRetryPolicyMatrix() {
        RetryPolicy p = new RetryPolicy(2, 1000);
        check("retry ok first", p.evaluate(100).retry);
        check("retry ok second", p.evaluate(100).retry);
        RetryPolicy.Verdict third = p.evaluate(100);
        check("retry stops at max", !third.retry && third.reason == RetryPolicy.Reason.MAX_RETRIES);

        RetryPolicy ctx = new RetryPolicy(5, 1000);
        RetryPolicy.Verdict over = ctx.evaluate(2000);
        check("retry blocked by context", !over.retry && over.reason == RetryPolicy.Reason.CONTEXT_LIMIT);

        RetryPolicy lock = new RetryPolicy(5, 1000);
        lock.lockProvider("401");
        RetryPolicy.Verdict locked = lock.evaluate(10);
        check("retry blocked by provider", !locked.retry && locked.reason == RetryPolicy.Reason.PROVIDER_LOCKED);
        lock.unlockProvider();
        check("retry unlocked", lock.evaluate(10).retry);
    }

    // -------------------------------------------------------------- 子代理

    private static void testSubAgentForeground() {
        ToolRegistry registry = new ToolRegistry()
                .register(new CalculatorTool())
                .register(new SubAgentTool());

        ScriptedLlmClient llm = new ScriptedLlmClient()
                .thenCall("派子代理",
                        ToolCall.of("s1", "dispatch_sub_agent",
                                Json.obj("prompt", "算 6*7", "name", "calc-bot", "foreground", true)))
                .thenCall("子代理调工具", ToolCall.of("s2", "calc", Json.obj("expression", "6*7")))
                .thenSay("42")
                .thenSay("主代理收尾：子代理说 42");

        AgentConfig cfg = AgentConfig.builder().maxAgentDepth(3).build();
        AgentLoop loop = loop(llm, registry, cfg, "sub", null);
        RunResult r = loop.run("派个活");
        loop.shutdown();

        checkEq("subagent parent completes", RunResult.Status.COMPLETED, r.status);
        boolean sawChild = false;
        for (Message m : r.messages) {
            if (m.role == Message.Role.TOOL && m.content != null && m.content.contains("42")) {
                sawChild = true;
            }
        }
        check("subagent result fed back to parent", sawChild);
    }

    private static void testSubAgentDepthLimit() {
        ToolRegistry registry = new ToolRegistry().register(new SubAgentTool());
        // 当前已在 depth 1，maxAgentDepth=2 → 再往下就是第 3 代，应被拒绝
        AgentConfig cfg = AgentConfig.builder().maxAgentDepth(2).build();
        AgentLoop loop = new AgentLoop(cfg, new ScriptedLlmClient(), registry,
                ApprovalGateway.builder().subAgentPolicy(ApprovalGateway.SubAgentPolicy.AUTO).build(),
                EventListener.NOOP, new TaskStore(), okDelivery(), "depth", "deep", 1, true);

        ToolContext ctx = new ToolContext("depth", "deep", 1, true, cfg, EventListener.NOOP,
                new TaskStore(), registry, new java.util.concurrent.atomic.AtomicBoolean(false),
                loop.subAgents());

        RunResult r = loop.subAgents().runForeground(ctx,
                new SubAgentRunner.Spec("x", "y", true, 0));

        checkEq("depth limit → error", RunResult.Status.ERROR, r.status);
        check("depth limit reported", r.error != null && r.error.contains("嵌套上限"));
        loop.shutdown();
    }

    // -------------------------------------------------------------- 后台任务

    private static void testBackgroundTask() throws Exception {
        ToolRegistry registry = new ToolRegistry()
                .register(new BackgroundTaskTool())
                .register(new QueryTaskTool());

        TaskStore store = new TaskStore();
        ToolContext ctx = new ToolContext("bg", "main", 0, true, AgentConfig.defaults(),
                EventListener.NOOP, store, registry,
                new java.util.concurrent.atomic.AtomicBoolean(false), null);

        BackgroundTaskTool bg = new BackgroundTaskTool();
        ToolResult res = bg.execute(ctx, ToolCall.of("b1", "run_in_background",
                Json.obj("label", "demo", "millis", 100)));

        check("background dispatch ok", !res.error);
        check("background returns uid", res.taskUid != null && !res.taskUid.isEmpty());
        checkEq("task stored", 1, store.size());

        Thread.sleep(400);
        TaskRecord rec = store.get(res.taskUid);
        check("background finished", rec != null && rec.isDone());
        check("background has result", rec != null && rec.result().contains("完成"));

        QueryTaskTool q = new QueryTaskTool();
        ToolResult qr = q.execute(ctx, ToolCall.of("q1", "query_task", Json.obj("task_uid", res.taskUid)));
        check("query finds task", !qr.error && qr.content.contains("demo"));

        ToolResult miss = q.execute(ctx, ToolCall.of("q2", "query_task", Json.obj("task_uid", "nope")));
        check("query missing is error", miss.error);

        bg.shutdown();
    }

    private static void testLinearBackgroundSuccess() throws Exception {
        final AtomicBoolean savedBeforeDelivery = new AtomicBoolean(false);
        final AtomicReference<TaskRecord> received = new AtomicReference<TaskRecord>();
        try (BackgroundCase test = new BackgroundCase(1, task -> {
            savedBeforeDelivery.set(task.isDone() && task.state() == TaskRecord.State.COMPLETED
                    && !task.result().isEmpty() && task.deliveryState() == TaskRecord.DeliveryState.PENDING);
            received.set(task);
            return true;
        })) {
            TaskRecord rec = test.run("linear");
            check("linear saved before delivery", savedBeforeDelivery.get());
            check("linear delivers the stored record", received.get() == rec);
            checkEq("linear mode", TaskRecord.Mode.LINEAR, rec.mode);
            checkEq("linear execution complete", TaskRecord.State.COMPLETED, rec.state());
            checkEq("linear delivery acknowledged", TaskRecord.DeliveryState.DELIVERED, rec.deliveryState());
            checkEq("linear executes once", 1, test.starts.get());
        }
    }

    private static void testLinearBackgroundRetry() throws Exception {
        final AtomicInteger attempts = new AtomicInteger();
        final AtomicReference<TaskRecord> first = new AtomicReference<TaskRecord>();
        final AtomicBoolean sameFinalResult = new AtomicBoolean(true);
        try (BackgroundCase test = new BackgroundCase(3, task -> {
            first.compareAndSet(null, task);
            if (first.get() != task || !task.isDone() || task.state() != TaskRecord.State.COMPLETED
                    || task.result().isEmpty()) {
                sameFinalResult.set(false);
            }
            int attempt = attempts.incrementAndGet();
            if (attempt == 1) {
                return false;
            }
            if (attempt == 2) {
                throw new IllegalStateException("temporary delivery failure");
            }
            return true;
        })) {
            TaskRecord rec = test.run("linear");
            checkEq("linear retries false and exception", 3, attempts.get());
            check("linear retries same saved final result", sameFinalResult.get());
            checkEq("linear retry never reexecutes", 1, test.starts.get());
            checkEq("linear retry preserves execution state", TaskRecord.State.COMPLETED, rec.state());
            checkEq("linear retry eventually delivered", TaskRecord.DeliveryState.DELIVERED, rec.deliveryState());
            checkEq("linear successful retry clears delivery error", null, rec.deliveryError());
        }
    }

    private static void testLinearBackgroundExhausted() throws Exception {
        final AtomicInteger attempts = new AtomicInteger();
        try (BackgroundCase test = new BackgroundCase(2, task -> {
            attempts.incrementAndGet();
            return false;
        })) {
            TaskRecord rec = test.run("linear");
            checkEq("linear delivery retries bounded", 2, attempts.get());
            checkEq("linear failed delivery keeps completed state", TaskRecord.State.COMPLETED, rec.state());
            check("linear failed delivery keeps final result", rec.isDone() && !rec.result().isEmpty());
            checkEq("linear failed delivery remains pending", TaskRecord.DeliveryState.PENDING, rec.deliveryState());
            check("linear delivery error separate from execution error",
                    rec.error() == null && rec.deliveryError() != null);
            checkEq("linear completed task not unfinished", 0, test.store.unfinished("background-test").size());
            for (int i = 0; i < 2; i++) {
                ToolResult query = new QueryTaskTool().execute(test.context,
                        ToolCall.of("query" + i, "query_task", Json.obj("task_uid", rec.uid)));
                check("linear pending result queryable " + i, !query.error
                        && query.content.contains(rec.result()) && query.content.contains("PENDING"));
            }
            checkEq("linear queries never reexecute", 1, test.starts.get());
            checkEq("linear queries never redeliver", 2, attempts.get());
        }
    }

    private static void testLinearBackgroundNoDelivery() throws Exception {
        try (BackgroundCase test = new BackgroundCase(1, null)) {
            TaskRecord rec = test.run("linear");
            check("linear without channel still finishes", rec.isDone() && !rec.result().isEmpty());
            checkEq("linear without channel remains pending", TaskRecord.DeliveryState.PENDING, rec.deliveryState());
            check("linear missing channel reported", rec.deliveryError() != null);
        }
    }

    private static void testLinearBackgroundCancelled() throws Exception {
        final AtomicBoolean terminalAtDelivery = new AtomicBoolean(false);
        try (BackgroundCase test = new BackgroundCase(1, task -> {
            terminalAtDelivery.set(task.isDone() && task.state() == TaskRecord.State.CANCELLED);
            return true;
        })) {
            test.aborted.set(true);
            TaskRecord rec = test.run("linear");
            check("linear cancellation saved before delivery", terminalAtDelivery.get());
            checkEq("linear cancellation remains cancelled", TaskRecord.State.CANCELLED, rec.state());
            checkEq("linear cancellation can be delivered", TaskRecord.DeliveryState.DELIVERED, rec.deliveryState());
            checkEq("linear cancellation not executed again", 1, test.starts.get());
        }
    }

    private static void testLinearBackgroundFailed() throws Exception {
        final AtomicBoolean terminalAtDelivery = new AtomicBoolean(false);
        try (BackgroundCase test = new BackgroundCase(1, task -> {
            terminalAtDelivery.set(task.isDone() && task.state() == TaskRecord.State.FAILED
                    && task.error() != null);
            return true;
        }, (type, detail) -> {
            if ("bg.started".equals(type)) {
                throw new IllegalStateException("scripted execution failure");
            }
        })) {
            TaskRecord rec = test.run("linear");
            check("linear execution failure saved before delivery", terminalAtDelivery.get());
            checkEq("linear delivered failure remains failed", TaskRecord.State.FAILED, rec.state());
            checkEq("linear execution failure delivered", TaskRecord.DeliveryState.DELIVERED, rec.deliveryState());
        }
    }

    private static void testLinearBackgroundInterruptedDelivery() throws Exception {
        final AtomicInteger attempts = new AtomicInteger();
        try (BackgroundCase test = new BackgroundCase(3, task -> {
            attempts.incrementAndGet();
            throw new InterruptedException("delivery interrupted");
        })) {
            TaskRecord rec = test.run("linear");
            checkEq("linear delivery interruption stops retry", 1, attempts.get());
            checkEq("linear interrupted delivery keeps completed state", TaskRecord.State.COMPLETED, rec.state());
            checkEq("linear interrupted delivery remains pending", TaskRecord.DeliveryState.PENDING, rec.deliveryState());
            check("linear interrupted delivery keeps final result", !rec.result().isEmpty());
        }
    }

    private static void testLinearBackgroundDeliveryObserverFailure() throws Exception {
        final AtomicInteger attempts = new AtomicInteger();
        try (BackgroundCase test = new BackgroundCase(3, task -> {
            attempts.incrementAndGet();
            return true;
        }, (type, detail) -> {
            if ("bg.deliveryOk".equals(type)) {
                throw new IllegalStateException("delivery observer failed after acceptance");
            }
        })) {
            TaskRecord rec = test.run("linear");
            checkEq("linear observer failure never redelivers", 1, attempts.get());
            checkEq("linear observer failure keeps delivered state", TaskRecord.DeliveryState.DELIVERED, rec.deliveryState());
            checkEq("linear observer failure never reexecutes", 1, test.starts.get());
        }
    }

    private static void testBackgroundPollCompatibility() throws Exception {
        for (String mode : new String[]{null, "poll"}) {
            final AtomicInteger attempts = new AtomicInteger();
            try (BackgroundCase test = new BackgroundCase(1, task -> {
                attempts.incrementAndGet();
                return true;
            })) {
                TaskRecord rec = test.run(mode);
                checkEq("poll mode preserved " + mode, TaskRecord.Mode.POLL, rec.mode);
                checkEq("poll legacy state preserved " + mode, TaskRecord.State.DELIVERED, rec.state());
                checkEq("poll does not push " + mode, 0, attempts.get());
                checkEq("poll delivery not requested " + mode,
                        TaskRecord.DeliveryState.NOT_REQUESTED, rec.deliveryState());
            }
        }
    }

    private static void testBackgroundInvalidMode() {
        try (BackgroundCase test = new BackgroundCase(1, null)) {
            ToolResult invalid = test.tool.execute(test.context, ToolCall.of("invalid", "run_in_background",
                    Json.obj("label", "invalid", "mode", "unknown", "millis", 0)));
            check("background rejects invalid mode", invalid.error);
            checkEq("background invalid mode creates no task", 0, test.store.size());
            checkEq("background invalid mode never executes", 0, test.starts.get());
        }
    }

    private static void testBackgroundDispatchRejected() {
        try (BackgroundCase test = new BackgroundCase(1, null)) {
            test.tool.shutdown();
            ToolResult rejected = test.tool.execute(test.context, ToolCall.of("rejected", "run_in_background",
                    Json.obj("label", "rejected", "mode", "linear", "millis", 0)));
            check("background rejected dispatch returns error", rejected.error);
            TaskRecord rec = test.store.ofSession("background-test").get(0);
            check("background rejected dispatch terminal", rec.isDone());
            checkEq("background rejected dispatch failed", TaskRecord.State.FAILED, rec.state());
            checkEq("background rejected dispatch never executes", 0, test.starts.get());
        }
    }

    private static void testLinearInboxLifecycle() throws Exception {
        // 0: 下一轮消费；1: 完成前关闭；2: 入队后、消费前关闭。
        for (int scenario = 0; scenario < 3; scenario++) {
            final CountDownLatch release = new CountDownLatch(1);
            final CountDownLatch finished = new CountDownLatch(1);
            final AtomicInteger starts = new AtomicInteger();
            EventListener events = (type, detail) -> {
                if ("bg.started".equals(type)) {
                    starts.incrementAndGet();
                    try {
                        awaitBackground(release, "release background execution");
                    } catch (InterruptedException e) {
                        Thread.currentThread().interrupt();
                        throw new IllegalStateException(e);
                    }
                } else if ("bg.done".equals(type)) {
                    finished.countDown();
                }
            };
            BackgroundTaskTool background = new BackgroundTaskTool();
            ToolRegistry registry = new ToolRegistry().register(background).register(new QueryTaskTool());
            TaskStore store = new TaskStore();
            AgentConfig config = AgentConfig.builder().deliveryMaxAttempts(1).build();
            ScriptedLlmClient llm = new ScriptedLlmClient()
                    .thenCall("dispatch", ToolCall.of("linear", "run_in_background",
                            Json.obj("label", "inbox", "mode", "linear", "millis", 0)))
                    .thenSay("submitted");
            AgentLoop loop = new AgentLoop(config, llm, registry, ApprovalGateway.builder().build(),
                    events, store, okDelivery(), "linear-inbox");
            try {
                checkEq("linear parent finishes without waiting " + scenario,
                        RunResult.Status.COMPLETED, loop.run("start").status);
                if (scenario == 1) {
                    loop.shutdown();
                }
                release.countDown();
                awaitBackground(finished, "linear inbox completion " + scenario);
                TaskRecord rec = store.ofSession("linear-inbox").get(0);
                checkEq("linear inbox task completes " + scenario, TaskRecord.State.COMPLETED, rec.state());
                if (scenario == 0) {
                    checkEq("linear inbox queued is not delivered", TaskRecord.DeliveryState.QUEUED, rec.deliveryState());
                    llm.thenSay("received");
                    RunResult next = loop.run("continue");
                    checkEq("linear inbox consumed then delivered", TaskRecord.DeliveryState.DELIVERED, rec.deliveryState());
                    checkEq("linear inbox injected once", 1, countTaskMessages(next.messages, rec.uid));
                    llm.thenSay("again");
                    checkEq("linear inbox not injected again", 1, countTaskMessages(loop.run("continue").messages, rec.uid));
                } else {
                    if (scenario == 2) {
                        checkEq("linear inbox queued before shutdown", TaskRecord.DeliveryState.QUEUED, rec.deliveryState());
                        loop.shutdown();
                    }
                    checkEq("linear shutdown preserves pending result " + scenario,
                            TaskRecord.DeliveryState.PENDING, rec.deliveryState());
                    ToolContext queryContext = new ToolContext("linear-inbox", "main", 0, true, config,
                            EventListener.NOOP, store, registry, new AtomicBoolean(false), null);
                    ToolResult query = new QueryTaskTool().execute(queryContext,
                            ToolCall.of("query", "query_task", Json.obj("task_uid", rec.uid)));
                    check("linear shutdown result queryable " + scenario,
                            !query.error && query.content.contains(rec.result()) && query.content.contains("PENDING"));
                }
                checkEq("linear inbox execution once " + scenario, 1, starts.get());
            } finally {
                release.countDown();
                loop.shutdown();
                background.shutdown();
            }
        }
    }

    private static int countTaskMessages(List<Message> messages, String uid) {
        int count = 0;
        for (Message message : messages) {
            if (message.role == Message.Role.SYSTEM && message.content != null
                    && message.content.contains("[后台任务完成] uid=" + uid + " ")) {
                count++;
            }
        }
        return count;
    }

    private static void awaitBackground(CountDownLatch latch, String name) throws InterruptedException {
        if (!latch.await(10, TimeUnit.SECONDS)) {
            throw new IllegalStateException("Timed out: " + name);
        }
    }

    private static void testQueryOtherSessions() {
        TaskStore store = new TaskStore();
        store.create("u1", TaskRecord.Kind.BACKGROUND, TaskRecord.Mode.POLL, "sessA", "main", "a");
        store.create("u2", TaskRecord.Kind.SUB_AGENT, TaskRecord.Mode.LINEAR, "sessB", "main", "b");

        checkEq("session A tasks", 1, store.ofSession("sessA").size());
        checkEq("other sessions from A", 1, store.otherSessions("sessA").size());
        checkEq("unfinished A", 1, store.unfinished("sessA").size());
    }

    // -------------------------------------------------------------- 回传

    private static void testDeliveryRetry() {
        final AtomicInteger attempts = new AtomicInteger(0);
        ResultDelivery flaky = new ResultDelivery() {
            @Override
            public boolean deliver(String sessionId, RunResult result) {
                return attempts.incrementAndGet() >= 3; // 前两次失败
            }
        };

        ToolRegistry registry = new ToolRegistry().register(new EchoTool());
        ScriptedLlmClient llm = new ScriptedLlmClient().thenSay("hi");

        AgentConfig cfg = AgentConfig.builder().deliveryMaxAttempts(5).build();
        AgentLoop loop = new AgentLoop(cfg, llm, registry,
                ApprovalGateway.builder().subAgentPolicy(ApprovalGateway.SubAgentPolicy.AUTO).build(),
                EventListener.NOOP, new TaskStore(), flaky, "deliver");
        RunResult r = loop.run("hi");
        loop.shutdown();

        checkEq("delivery retried until success", 3, attempts.get());
        checkEq("delivery run still completes", RunResult.Status.COMPLETED, r.status);
    }

    // -------------------------------------------------------------- 工具类

    private static ResultDelivery okDelivery() {
        return new ResultDelivery() {
            @Override
            public boolean deliver(String sessionId, RunResult result) {
                return true;
            }
        };
    }

    private static AgentLoop loop(LlmClient llm, ToolRegistry registry, AgentConfig cfg,
                                  String session, ResultDelivery delivery) {
        return new AgentLoop(cfg, llm, registry,
                ApprovalGateway.builder().subAgentPolicy(ApprovalGateway.SubAgentPolicy.AUTO).build(),
                EventListener.NOOP, new TaskStore(),
                delivery == null ? okDelivery() : delivery, session);
    }

    private static String pad(int n) {
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < n; i++) {
            sb.append('x');
        }
        return sb.toString();
    }

    /** 用有界等待同步后台线程，断言始终只在主测试线程执行。 */
    private static final class BackgroundCase implements AutoCloseable {
        final BackgroundTaskTool tool = new BackgroundTaskTool();
        final TaskStore store = new TaskStore();
        final AtomicInteger starts = new AtomicInteger();
        final AtomicBoolean aborted = new AtomicBoolean();
        final CountDownLatch finished = new CountDownLatch(1);
        final ToolContext context;

        BackgroundCase(int attempts, TaskDelivery delivery) {
            this(attempts, delivery, EventListener.NOOP);
        }

        BackgroundCase(int attempts, TaskDelivery delivery, EventListener observer) {
            EventListener events = (type, detail) -> {
                if ("bg.started".equals(type)) {
                    starts.incrementAndGet();
                }
                observer.onEvent(type, detail);
                if ("bg.done".equals(type)) {
                    finished.countDown();
                }
            };
            context = new ToolContext("background-test", "main", 0, true,
                    AgentConfig.builder().deliveryMaxAttempts(attempts).build(), events,
                    store, new ToolRegistry().register(tool), aborted, null, delivery);
        }

        TaskRecord run(String mode) throws Exception {
            Map<String, Object> args = Json.obj("label", "linear-test", "millis", 0);
            if (mode != null) {
                args.put("mode", mode);
            }
            ToolResult dispatch = tool.execute(context, ToolCall.of("background", "run_in_background", args));
            if (dispatch.error) {
                throw new IllegalStateException(dispatch.content);
            }
            awaitBackground(finished, "background completion");
            return store.get(dispatch.taskUid);
        }

        @Override
        public void close() {
            tool.shutdown();
        }
    }

    /** 需要审批的工具。 */
    private static final class NeedsApprovalTool implements Tool {
        static final AtomicInteger executed = new AtomicInteger(0);
        private final ToolSchema schema = new ToolSchema("guarded", "需要审批",
                Json.obj("type", "object", "properties", Json.obj("v", Json.obj("type", "string"))));

        @Override
        public ToolSchema schema() {
            return schema;
        }

        @Override
        public boolean requiresApproval() {
            return true;
        }

        @Override
        public ToolResult execute(ToolContext ctx, ToolCall call) {
            executed.incrementAndGet();
            return ToolResult.ok(call.id, call.name, "executed");
        }
    }
}

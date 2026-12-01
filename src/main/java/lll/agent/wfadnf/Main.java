package lll.agent.wfadnf;

import java.util.List;

import lll.agent.wfadnf.tools.BackgroundTaskTool;
import lll.agent.wfadnf.tools.CalculatorTool;
import lll.agent.wfadnf.tools.EchoTool;
import lll.agent.wfadnf.tools.QueryTaskTool;
import lll.agent.wfadnf.tools.SleepTool;
import lll.agent.wfadnf.tools.SubAgentTool;

/**
 * 可运行的示例。不联网，用剧本模型把设计图里的几条主线各走一遍。
 *
 * <pre>
 *   java -cp out lll.agent.wfadnf.Main          # 全部场景
 *   java -cp out lll.agent.wfadnf.Main calc     # 只跑某个
 * </pre>
 */
public final class Main {

    public static void main(String[] args) {
        String only = args.length > 0 ? args[0] : "all";
        System.out.println("=== Agent Loop demo (package lll.agent.wfadnf) ===");

        if (only.equals("all") || only.equals("basic")) {
            scenarioBasic();
        }
        if (only.equals("all") || only.equals("parallel")) {
            scenarioParallel();
        }
        if (only.equals("all") || only.equals("retry")) {
            scenarioRetry();
        }
        if (only.equals("all") || only.equals("approval")) {
            scenarioApproval();
        }
        if (only.equals("all") || only.equals("subagent")) {
            scenarioSubAgent();
        }
        if (only.equals("all") || only.equals("compact")) {
            scenarioCompact();
        }
        System.out.println("=== done ===");
    }

    // ------------------------------------------------------------ 场景 1 基础

    /** 模型要一次工具 → 工具结果回填 → 模型收尾。 */
    private static void scenarioBasic() {
        header("① 基础循环：工具调用 → 结果回填 → 收尾");

        ToolRegistry registry = standardRegistry();
        ScriptedLlmClient llm = new ScriptedLlmClient()
                .thenCall("先算一下这个式子",
                        ToolCall.of("c1", "calc", Json.obj("expression", "(1+2)*3/4")))
                .thenSay("算出来是 2.25。");

        AgentLoop loop = newLoop(llm, registry, AgentConfig.defaults(), "sess-basic");
        RunResult r = loop.run("帮我算 (1+2)*3/4");
        print(r);
        loop.shutdown();
    }

    // -------------------------------------------------------- 场景 2 并行上限

    /** 四个 300ms 的调用，并行度 4 vs 1，看总耗时。 */
    private static void scenarioParallel() {
        header("① 并行上限：4 个 300ms 调用，并行度 4 / 1");

        for (int limit : new int[]{4, 1}) {
            ToolRegistry registry = new ToolRegistry().register(new SleepTool(5000));
            ScriptedLlmClient llm = new ScriptedLlmClient()
                    .thenCall("并行跑四个",
                            ToolCall.of("s1", "sleep", Json.obj("millis", 300)),
                            ToolCall.of("s2", "sleep", Json.obj("millis", 300)),
                            ToolCall.of("s3", "sleep", Json.obj("millis", 300)),
                            ToolCall.of("s4", "sleep", Json.obj("millis", 300)))
                    .thenSay("都跑完了。");

            AgentConfig cfg = AgentConfig.builder().maxToolParallelism(limit).build();
            AgentLoop loop = newLoop(llm, registry, cfg, "sess-par-" + limit);
            long t0 = System.currentTimeMillis();
            RunResult r = loop.run("并行测试");
            long cost = System.currentTimeMillis() - t0;
            System.out.println("  并行度=" + limit + " 耗时 " + cost + "ms → " + r.status);
            loop.shutdown();
        }
    }

    // ------------------------------------------------------------ 场景 3 重试

    /** 先两次瞬时失败，第三次成功。 */
    private static void scenarioRetry() {
        header("⑤ 重试判定：两次瞬时失败后成功");

        ToolRegistry registry = standardRegistry();
        ScriptedLlmClient llm = new ScriptedLlmClient()
                .thenFail(LlmClient.Failure.TRANSIENT)
                .thenFail(LlmClient.Failure.TRANSIENT)
                .thenSay("重试之后终于通了。");

        AgentConfig cfg = AgentConfig.builder().maxRetries(3).build();
        AgentLoop loop = newLoop(llm, registry, cfg, "sess-retry");
        RunResult r = loop.run("试试重试");
        print(r);
        System.out.println("  模型被调用 " + llm.callCount() + " 次，重试计数 " + r.retries);
        loop.shutdown();

        // 提供商锁定：FATAL 之后不再重试
        header("⑤ 提供商锁定：FATAL 不重试");
        ScriptedLlmClient locked = new ScriptedLlmClient()
                .thenFail(LlmClient.Failure.FATAL)
                .thenSay("不该走到这里");
        AgentLoop loop2 = newLoop(locked, standardRegistry(), AgentConfig.defaults(), "sess-lock");
        RunResult r2 = loop2.run("鉴权失败");
        System.out.println("  " + r2.status + " 错误=" + r2.error);
        System.out.println("  模型被调用 " + locked.callCount() + " 次（应为 1）");
        loop2.shutdown();
    }

    // ------------------------------------------------------------ 场景 4 审批

    /** 审批拒绝 → 工具不执行，错误回喂模型。 */
    private static void scenarioApproval() {
        header("① 审批链：用户拒绝危险工具");

        ToolRegistry registry = new ToolRegistry().register(new DangerousTool());
        ScriptedLlmClient llm = new ScriptedLlmClient()
                .thenCall("我要删点东西", ToolCall.of("d1", "danger_delete", Json.obj("path", "/tmp/x")))
                .thenSay("既然被拒了，那我不删了。");

        ApprovalGateway approvals = ApprovalGateway.builder()
                .userHandler(request -> {
                    System.out.println("  用户审批请求: " + request);
                    return Approval.Decision.DENIED;
                })
                .events(new ConsoleEvents("  "))
                .build();

        AgentConfig cfg = AgentConfig.defaults();
        AgentLoop loop = new AgentLoop(cfg, llm, registry, approvals,
                new ConsoleEvents("  "), new TaskStore(), ResultDelivery.toStdout(), "sess-approval");
        RunResult r = loop.run("删掉 /tmp/x");
        print(r);
        loop.shutdown();
    }

    // ---------------------------------------------------------- 场景 5 子代理

    /** 主代理派子代理，子代理自己调工具。 */
    private static void scenarioSubAgent() {
        header("④ 子代理：主代理派一个前台子代理");

        ToolRegistry registry = standardRegistry();

        // 剧本分两段：第一段是主代理的，第二段是子代理的。
        // 同一个 ScriptedLlmClient 被父子共用，所以按调用顺序排。
        ScriptedLlmClient llm = new ScriptedLlmClient()
                // 主代理第 1 步：派子代理
                .thenCall("这个子任务交给子代理",
                        ToolCall.of("a1", "dispatch_sub_agent",
                                Json.obj("prompt", "帮我算 6*7", "name", "计算员", "foreground", true)))
                // 子代理第 1 步：调 calc
                .thenCall("子代理来算", ToolCall.of("b1", "calc", Json.obj("expression", "6*7")))
                // 子代理第 2 步：收尾
                .thenSay("6*7 = 42")
                // 主代理第 2 步：收尾
                .thenSay("子代理算出来是 42。");

        AgentConfig cfg = AgentConfig.builder().maxAgentDepth(3).build();
        AgentLoop loop = newLoop(llm, registry, cfg, "sess-sub");
        RunResult r = loop.run("让子代理算 6*7");
        print(r);
        loop.shutdown();
    }

    // ---------------------------------------------------------- 场景 6 上下文

    /** 上下文超门限 → 自动压缩。 */
    private static void scenarioCompact() {
        header("⑥ 上下文压缩：超门限后折叠早期消息");

        ToolRegistry registry = standardRegistry();
        StringBuilder big = new StringBuilder();
        for (int i = 0; i < 400; i++) {
            big.append("这是一段用来撑大上下文的填充文本。");
        }

        ScriptedLlmClient llm = new ScriptedLlmClient()
                .thenCall("第一步", ToolCall.of("e1", "echo", Json.obj("text", big.toString())))
                .thenCall("第二步", ToolCall.of("e2", "echo", Json.obj("text", big.toString())))
                .thenCall("第三步", ToolCall.of("e3", "echo", Json.obj("text", big.toString())))
                .thenSay("压过了，还能接着聊。");

        AgentConfig cfg = AgentConfig.builder()
                .contextTokenLimit(2000)
                .autoCompact(true)
                .keepRecentMessages(4)
                .build();
        AgentLoop loop = newLoop(llm, registry, cfg, "sess-compact");
        RunResult r = loop.run("把上下文撑爆试试");
        print(r);
        System.out.println("  最终消息数 " + r.messages.size());
        loop.shutdown();
    }

    // ---------------------------------------------------------------- helpers

    private static ToolRegistry standardRegistry() {
        return new ToolRegistry()
                .register(new EchoTool())
                .register(new CalculatorTool())
                .register(new SleepTool(5000))
                .register(new SubAgentTool())
                .register(new BackgroundTaskTool())
                .register(new QueryTaskTool());
    }

    private static AgentLoop newLoop(LlmClient llm, ToolRegistry registry, AgentConfig cfg, String session) {
        ApprovalGateway approvals = ApprovalGateway.builder()
                .subAgentPolicy(ApprovalGateway.SubAgentPolicy.AUTO)
                .events(new ConsoleEvents("  "))
                .build();
        AgentLoop loop = new AgentLoop(cfg, llm, registry, approvals,
                new ConsoleEvents("  "), new TaskStore(), ResultDelivery.toStdout(), session);
        loop.systemPrompt("你是一个用于演示 Agent Loop 的助手。");
        return loop;
    }

    private static void header(String title) {
        System.out.println();
        System.out.println("──────────────────────────────────────────────");
        System.out.println(title);
        System.out.println("──────────────────────────────────────────────");
    }

    private static void print(RunResult r) {
        System.out.println("  状态: " + r.status);
        System.out.println("  步数: " + r.steps + "  重试: " + r.retries + "  用量: " + r.usage);
        System.out.println("  输出: " + r.output);
        if (r.error != null) {
            System.out.println("  错误: " + r.error);
        }
        System.out.println("  消息轨迹:");
        List<Message> msgs = r.messages;
        for (int i = 0; i < msgs.size(); i++) {
            String line = msgs.get(i).toString();
            if (line.length() > 110) {
                line = line.substring(0, 110) + "…";
            }
            System.out.println("    " + i + " " + line);
        }
    }

    /** 需要审批的工具示例。 */
    private static final class DangerousTool implements Tool {
        private final ToolSchema schema = new ToolSchema("danger_delete",
                "删除文件（示例：需要用户审批）",
                Json.obj("type", "object",
                        "properties", Json.obj("path", Json.obj("type", "string")),
                        "required", Json.arr("path")));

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
            return ToolResult.ok(call.id, call.name, "删了 " + Json.string(call.arguments, "path", "?"));
        }
    }

    /** 把事件打到终端。 */
    static final class ConsoleEvents implements EventListener {
        private final String prefix;

        ConsoleEvents(String prefix) {
            this.prefix = prefix;
        }

        @Override
        public void onEvent(String kind, String detail) {
            System.out.println(prefix + "[" + kind + "] " + detail);
        }
    }
}

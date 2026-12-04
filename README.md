# Agent Loop（`lll.agent.wfadnf`）

一份按设计图实现的 Agent Loop 参考实现。纯 Java，**零第三方依赖**，同一份源码在
Termux / Android / Windows / Linux / macOS 上都能直接 `javac` 编译运行。

设计图里的六个模块，代码里一一对应：

| 设计图 | 类 |
| --- | --- |
| ① 主代理循环 | `AgentLoop`、`ToolDispatcher` |
| ② 主代理后台任务 | `tools/BackgroundTaskTool`、`tools/QueryTaskTool`、`TaskStore` |
| ③ 历史任务查询 | `tools/QueryTaskTool`、`TaskStore.otherSessions` |
| ④ 子代理 | `SubAgentRunner`、`tools/SubAgentTool` |
| ⑤ 重试条件 S | `RetryPolicy` |
| ⑥ 上下文限制与压缩 | `ContextCompactor` |

## 为什么能多平台

- 只用 `java.net.HttpURLConnection` 和 `java.util.concurrent`，都是 JDK 8 就有的东西
- 不引 Gson / Jackson，自带一个 200 行的 `Json`
- 不用 `ScriptEngine`（Android 上没 Nashorn），表达式求值自己写递归下降
- 语法锁在 Java 8，Android 的 desugaring、老 JDK 都能吃
- 构建脚本给两份：`build.sh`（Termux / Linux / macOS / Git Bash）和 `build.ps1`（Windows）

## 编译与运行

```bash
# Termux: pkg install openjdk-17
./build.sh          # 编译 + 自测
./build.sh run      # 跑 Demo
./build.sh test     # 只跑自测
```

```powershell
# Windows
.\build.ps1
.\build.ps1 run
```

不跑脚本也行：

```bash
mkdir -p out
find src/main/java -name '*.java' > sources.txt
javac -encoding UTF-8 -d out @sources.txt
java -cp out lll.agent.wfadnf.Main
```

## 接真实模型

```java
LlmClient llm = new OpenAiCompatibleClient(
        "https://api.deepseek.com/v1",   // 任何 OpenAI 兼容端点
        System.getenv("DEEPSEEK_API_KEY"),
        "deepseek-chat");

ToolRegistry registry = new ToolRegistry()
        .register(new EchoTool())
        .register(new CalculatorTool())
        .register(new SubAgentTool())
        .register(new QueryTaskTool());

ApprovalGateway approvals = ApprovalGateway.builder()
        .userHandler(request -> askHuman(request))   // 换成你的 UI 弹窗
        .subAgentPolicy(ApprovalGateway.SubAgentPolicy.MAIN_AGENT)
        .build();

AgentLoop loop = new AgentLoop(
        AgentConfig.builder().maxToolParallelism(4).maxRetries(3).build(),
        llm, registry, approvals, myEventListener,
        new TaskStore(), myDelivery, "session-1");

loop.systemPrompt("你是一个助手。");
RunResult r = loop.run("帮我把这件事做完");
```

## 设计图里几个容易漏的点

**并行上限不是"分批发"就完事。** `ToolDispatcher.executeBatch` 先灌满窗口，
跑完一个补一个，并且**工具结果按原顺序回填**——模型那边的 `tool_calls` 顺序和
`tool` 消息顺序必须严格配对，错一个就整轮报消息序列非法。

**工具永远在别的线程跑。** 哪怕并行度是 1 也不在当前线程执行，否则中止信号打不进去。

**后台任务的回传会失败。** 设计图里"尝试回传 → 回传失败"出现了三次，
`AgentLoop.deliverWithRetry` 是同一套逻辑；后台子代理回传失败时结果留在
`TaskRecord` 里，主代理下一轮用 `query_task` 还能捞回来。

**压缩要避开前台任务。** `ContextCompactor.plan` 里那个 `foregroundRunning` 判断
不是多余的：前台子代理正在用这段历史，压缩会把它抽走。

**重试三个条件是"与"。** `RetryPolicy.evaluate` 里提供商锁定和上下文超限
都会让 S = 否，只有三者都过才 +1。`FATAL`（401/403/404）会直接锁提供商，
后面连试都不试。

**嵌套有天花板。** `maxAgentDepth` 默认 3：main → child → grandchild，
第三层再派直接拒绝，否则模型很容易自己把自己递归到栈溢出。

## 自测覆盖

`SelfTest` 有 69 条断言，覆盖：JSON 往返与转义、消息 wire 格式、坏参数识别、
并行度 4 vs 1 的实际耗时、工具不存在、审批拒绝、重试到成功、提供商锁定、
最大步数、中止、上下文压缩、重试判定矩阵、前台子代理、嵌套上限、
后台任务派发与查询、跨会话查询、回传重试。

CI 在 Ubuntu / Windows / macOS × JDK 8 / 11 / 17 / 21 上跑同一套断言
（macOS 无 Temurin 8、Windows 用 11 顶替 8），三个平台结果一致。

```bash
./build.sh test
```

## 目录

```
src/main/java/lll/agent/wfadnf/
├── AgentLoop.java            主循环
├── AgentConfig.java          运行参数
├── Approval.java             审批数据结构
├── ApprovalGateway.java      审批链
├── ContextCompactor.java     ⑥ 上下文压缩
├── EventListener.java        事件出口
├── Json.java                 零依赖 JSON
├── LlmClient.java            模型接口
├── Message.java              消息
├── OpenAiCompatibleClient.java
├── ResultDelivery.java       回传
├── RetryPolicy.java          ⑤ 重试判定
├── RunResult.java            运行结果
├── ScriptedLlmClient.java    剧本模型（测试用）
├── SubAgentRunner.java       ④ 子代理调度
├── TaskRecord.java           任务记录
├── TaskStore.java            任务存储
├── Tool.java / ToolCall.java / ToolContext.java / ToolDispatcher.java
├── ToolRegistry.java / ToolResult.java / ToolSchema.java
├── Usage.java
├── Main.java                 可运行 Demo
└── tools/                    内置工具
```

## License

GNU AGPL-3.0

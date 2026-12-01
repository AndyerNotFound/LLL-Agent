package lll.agent.wfadnf.tools;

import java.util.Map;

import lll.agent.wfadnf.Json;
import lll.agent.wfadnf.Tool;
import lll.agent.wfadnf.ToolCall;
import lll.agent.wfadnf.ToolContext;
import lll.agent.wfadnf.ToolResult;
import lll.agent.wfadnf.ToolSchema;

/**
 * 慢工具。用来观察并行上限：并行度 4 时四个 300ms 的调用应该总耗时接近 300ms，
 * 并行度 1 时接近 1200ms。
 */
public final class SleepTool implements Tool {

    private final ToolSchema schema;
    private final long maxMillis;

    public SleepTool(long maxMillis) {
        this.maxMillis = maxMillis;
        this.schema = new ToolSchema("sleep", "睡眠指定毫秒后返回，用于测试并行与超时",
                Json.obj("type", "object",
                        "properties", Json.obj(
                                "millis", Json.obj("type", "integer", "description", "睡眠毫秒数")),
                        "required", Json.arr("millis")));
    }

    @Override
    public ToolSchema schema() {
        return schema;
    }

    @Override
    public ToolResult execute(ToolContext ctx, ToolCall call) throws Exception {
        long ms = Json.longValue(call.arguments, "millis", 0L);
        if (ms < 0 || ms > maxMillis) {
            return ToolResult.err(call.id, call.name, "millis 必须在 0.." + maxMillis + " 之间");
        }
        long start = System.currentTimeMillis();
        // 分片睡，好让中止信号更快生效
        long remaining = ms;
        while (remaining > 0) {
            ctx.checkAbort();
            long slice = Math.min(50L, remaining);
            Thread.sleep(slice);
            remaining -= slice;
        }
        return ToolResult.ok(call.id, call.name, "睡了 " + (System.currentTimeMillis() - start) + "ms");
    }
}

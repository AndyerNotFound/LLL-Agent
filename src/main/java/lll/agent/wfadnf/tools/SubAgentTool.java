package lll.agent.wfadnf.tools;

import java.util.Map;

import lll.agent.wfadnf.Json;
import lll.agent.wfadnf.RunResult;
import lll.agent.wfadnf.SubAgentRunner;
import lll.agent.wfadnf.Tool;
import lll.agent.wfadnf.ToolCall;
import lll.agent.wfadnf.ToolContext;
import lll.agent.wfadnf.ToolResult;
import lll.agent.wfadnf.ToolSchema;

/**
 * 派子代理，对应设计图 ④。
 *
 * <p>前台子代理阻塞等结果直接回给主代理；后台子代理立刻返回 taskUid，
 * 结果走回传链路进主代理收件箱。
 */
public final class SubAgentTool implements Tool {

    private final ToolSchema schema;

    public SubAgentTool() {
        this.schema = new ToolSchema("dispatch_sub_agent",
                "派一个子代理去独立完成子任务。前台会等它跑完并返回结果，后台立刻返回 task_uid",
                Json.obj("type", "object",
                        "properties", Json.obj(
                                "prompt", Json.obj("type", "string", "description", "给子代理的完整任务描述，它看不到主对话"),
                                "name", Json.obj("type", "string", "description", "子代理名字，便于日志区分"),
                                "foreground", Json.obj("type", "boolean", "description", "true 前台等待，false 后台运行")),
                        "required", Json.arr("prompt")));
    }

    @Override
    public ToolSchema schema() {
        return schema;
    }

    @Override
    public boolean isAsync() {
        return true;
    }

    @Override
    public ToolResult execute(ToolContext ctx, ToolCall call) {
        if (ctx.subAgents == null) {
            return ToolResult.err(call.id, call.name, "当前上下文不能派子代理（已在最深层）");
        }
        String prompt = Json.string(call.arguments, "prompt", "").trim();
        if (prompt.isEmpty()) {
            return ToolResult.err(call.id, call.name, "prompt 不能为空");
        }
        String name = Json.string(call.arguments, "name", "sub");
        boolean fg = Json.bool(call.arguments, "foreground", true);

        SubAgentRunner.Spec spec = new SubAgentRunner.Spec(name, prompt, fg, 0);

        if (fg) {
            RunResult r = ctx.subAgents.runForeground(ctx, spec);
            if (r.status == RunResult.Status.ERROR) {
                return ToolResult.err(call.id, call.name, "子代理失败: " + r.error);
            }
            return ToolResult.ok(call.id, call.name,
                    "[子代理 " + r.agentId + " " + r.status + "]\n" + r.output);
        }

        try {
            String uid = ctx.subAgents.runBackground(ctx, spec);
            return ToolResult.ok(call.id, call.name,
                    "已派发后台子代理，task_uid=" + uid + "。用 query_task 查进度，或等结果自动注入。", uid);
        } catch (IllegalStateException e) {
            return ToolResult.err(call.id, call.name, e.getMessage());
        }
    }
}

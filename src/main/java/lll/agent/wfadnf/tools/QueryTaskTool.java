package lll.agent.wfadnf.tools;

import java.util.List;

import lll.agent.wfadnf.Json;
import lll.agent.wfadnf.TaskRecord;
import lll.agent.wfadnf.Tool;
import lll.agent.wfadnf.ToolCall;
import lll.agent.wfadnf.ToolContext;
import lll.agent.wfadnf.ToolResult;
import lll.agent.wfadnf.ToolSchema;

/**
 * 查询后台任务，对应设计图 ② 的“主代理查询后台任务”
 * 与 ③ 的“主代理查询历史任务”。
 */
public final class QueryTaskTool implements Tool {

    private final ToolSchema schema;

    public QueryTaskTool() {
        this.schema = new ToolSchema("query_task",
                "查询后台任务或历史任务。给 task_uid 查单个；不给则列出本会话任务；scope=other 查其他会话",
                Json.obj("type", "object",
                        "properties", Json.obj(
                                "task_uid", Json.obj("type", "string", "description", "要查的任务 UID")),
                        "required", Json.arr()));
    }

    @Override
    public ToolSchema schema() {
        return schema;
    }

    @Override
    public ToolResult execute(ToolContext ctx, ToolCall call) {
        String uid = Json.string(call.arguments, "task_uid", "").trim();
        String scope = Json.string(call.arguments, "scope", "session");

        if (!uid.isEmpty()) {
            TaskRecord rec = ctx.tasks.get(uid);
            if (rec == null) {
                return ToolResult.err(call.id, call.name, "找不到任务 " + uid);
            }
            StringBuilder sb = new StringBuilder();
            sb.append("任务 ").append(rec.uid).append('\n');
            sb.append("类型: ").append(rec.kind).append(" / ").append(rec.mode).append('\n');
            sb.append("状态: ").append(rec.state()).append('\n');
            if (rec.kind == TaskRecord.Kind.BACKGROUND && rec.mode == TaskRecord.Mode.LINEAR) {
                sb.append("执行结束: ").append(rec.isDone()).append('\n');
                sb.append("回传状态: ").append(rec.deliveryState()).append('\n');
                if (rec.deliveryError() != null) {
                    sb.append("回传错误: ").append(rec.deliveryError()).append('\n');
                }
            }
            sb.append("标签: ").append(rec.label).append('\n');
            if (rec.error() != null) {
                sb.append("错误: ").append(rec.error()).append('\n');
            }
            if (!rec.result().isEmpty()) {
                sb.append("结果: ").append(rec.result()).append('\n');
            }
            List<String> notes = rec.notes();
            if (!notes.isEmpty()) {
                sb.append("进度: ").append(notes.get(notes.size() - 1)).append('\n');
            }
            return ToolResult.ok(call.id, call.name, sb.toString());
        }

        // 会话内是否有任务 → 有就列本会话 → 再查其他会话
        List<TaskRecord> mine = ctx.tasks.ofSession(ctx.sessionId);
        List<TaskRecord> others = ctx.tasks.otherSessions(ctx.sessionId);

        StringBuilder sb = new StringBuilder();
        if (mine.isEmpty()) {
            sb.append("本会话暂无任务记录。\n");
        } else {
            sb.append("本会话任务 ").append(mine.size()).append(" 个:\n");
            for (TaskRecord r : mine) {
                sb.append("- ").append(r.summary()).append('\n');
            }
        }
        if ("other".equals(scope)) {
            if (others.isEmpty()) {
                sb.append("其他会话无任务记录。\n");
            } else {
                sb.append("其他会话任务 ").append(others.size()).append(" 个:\n");
                for (TaskRecord r : others) {
                    sb.append("- [").append(r.sessionId).append("] ").append(r.summary()).append('\n');
                }
            }
        }
        return ToolResult.ok(call.id, call.name, sb.toString());
    }
}

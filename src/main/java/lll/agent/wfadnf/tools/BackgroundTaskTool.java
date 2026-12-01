package lll.agent.wfadnf.tools;

import java.util.Map;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicInteger;

import lll.agent.wfadnf.Json;
import lll.agent.wfadnf.TaskRecord;
import lll.agent.wfadnf.Tool;
import lll.agent.wfadnf.ToolCall;
import lll.agent.wfadnf.ToolContext;
import lll.agent.wfadnf.ToolResult;
import lll.agent.wfadnf.ToolSchema;

/**
 * 后台任务，对应设计图 ②。
 *
 * <p>派发成功 → 拿 taskUid 落库 → 立刻回执；派发失败 → 错误直接回给用户。
 * 真正的计算在后台线程跑，结果写回任务记录，主代理之后用 query_task 取。
 */
public final class BackgroundTaskTool implements Tool {

    private final ToolSchema schema;
    private final ExecutorService pool;
    private final AtomicInteger seq = new AtomicInteger(1);

    public BackgroundTaskTool() {
        this.schema = new ToolSchema("run_in_background",
                "把一段计算放到后台跑，立刻返回 task_uid。适合耗时但不需要马上结果的工作",
                Json.obj("type", "object",
                        "properties", Json.obj(
                                "label", Json.obj("type", "string", "description", "任务标签"),
                                "millis", Json.obj("type", "integer", "description", "模拟耗时毫秒数")),
                        "required", Json.arr("label")));
        this.pool = Executors.newFixedThreadPool(4, r -> {
            Thread t = new Thread(r, "agent-bg-" + seq.getAndIncrement());
            t.setDaemon(true);
            return t;
        });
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
    public ToolResult execute(final ToolContext ctx, ToolCall call) {
        final String label = Json.string(call.arguments, "label", "task");
        final long millis = Math.max(0L, Json.longValue(call.arguments, "millis", 500L));

        final String uid = ctx.tasks.nextUid("bg");
        final TaskRecord rec;
        try {
            rec = ctx.tasks.create(uid, TaskRecord.Kind.BACKGROUND, TaskRecord.Mode.POLL,
                    ctx.sessionId, ctx.agentId, label);
        } catch (RuntimeException e) {
            // 派发失败
            ctx.events.onEvent("bg.dispatchFail", String.valueOf(e));
            return ToolResult.err(call.id, call.name, "后台任务派发失败: " + e.getMessage());
        }

        pool.submit(new Runnable() {
            @Override
            public void run() {
                rec.state(TaskRecord.State.RUNNING);
                try {
                    long remaining = millis;
                    while (remaining > 0) {
                        long slice = Math.min(100L, remaining);
                        Thread.sleep(slice);
                        remaining -= slice;
                        rec.note("剩余 " + remaining + "ms");
                    }
                    rec.result("后台任务 [" + label + "] 完成，耗时 " + millis + "ms");
                    rec.state(TaskRecord.State.DELIVERED);
                    rec.markDone();
                    ctx.events.onEvent("bg.done", uid);
                } catch (InterruptedException e) {
                    rec.fail("被中断");
                    Thread.currentThread().interrupt();
                }
            }
        });

        ctx.events.onEvent("bg.dispatch", uid + " " + label);
        return ToolResult.ok(call.id, call.name,
                "后台任务已派发，task_uid=" + uid + "。用 query_task 查询结果。", uid);
    }

    public void shutdown() {
        pool.shutdownNow();
    }
}

package lll.agent.wfadnf.tools;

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
 * 线性模式在执行终态保存后主动回传；回传失败只重试投递，不再执行任务。
 */
public final class BackgroundTaskTool implements Tool {

    private final ToolSchema schema;
    private final ExecutorService pool;
    private final AtomicInteger seq = new AtomicInteger(1);

    public BackgroundTaskTool() {
        this.schema = new ToolSchema("run_in_background",
                "把一段计算放到后台跑，立刻返回 task_uid。默认 poll 查询；mode=linear 完成后主动回传",
                Json.obj("type", "object",
                        "properties", Json.obj(
                                "label", Json.obj("type", "string", "description", "任务标签"),
                                "millis", Json.obj("type", "integer", "description", "模拟耗时毫秒数"),
                                "mode", Json.obj("type", "string", "enum", Json.arr("poll", "linear"),
                                        "default", "poll", "description", "poll 查询进度；linear 完成后回传最终结果")),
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
        String modeName = Json.string(call.arguments, "mode", "poll");
        final TaskRecord.Mode mode;
        if ("linear".equals(modeName)) {
            mode = TaskRecord.Mode.LINEAR;
        } else if ("poll".equals(modeName)) {
            mode = TaskRecord.Mode.POLL;
        } else {
            return ToolResult.err(call.id, call.name, "mode 必须是 poll 或 linear");
        }

        final String uid = ctx.tasks.nextUid("bg");
        final TaskRecord rec;
        try {
            rec = ctx.tasks.create(uid, TaskRecord.Kind.BACKGROUND, mode,
                    ctx.sessionId, ctx.agentId, label);
        } catch (RuntimeException e) {
            // 派发失败
            ctx.events.onEvent("bg.dispatchFail", String.valueOf(e));
            return ToolResult.err(call.id, call.name, "后台任务派发失败: " + e.getMessage());
        }

        Runnable task = new Runnable() {
            @Override
            public void run() {
                rec.state(TaskRecord.State.RUNNING);
                try {
                    ctx.events.onEvent("bg.started", uid);
                    if (mode == TaskRecord.Mode.LINEAR) {
                        ctx.checkAbort();
                    }
                    long remaining = millis;
                    while (remaining > 0) {
                        long slice = Math.min(100L, remaining);
                        Thread.sleep(slice);
                        remaining -= slice;
                        if (mode == TaskRecord.Mode.LINEAR) {
                            ctx.checkAbort();
                        }
                        rec.note("剩余 " + remaining + "ms");
                    }
                    String output = "后台任务 [" + label + "] 完成，耗时 " + millis + "ms";
                    if (mode == TaskRecord.Mode.LINEAR) {
                        rec.complete(output);
                    } else {
                        // 保留原有轮询路径，不新增主动回传。
                        rec.result(output);
                        rec.state(TaskRecord.State.DELIVERED);
                        rec.markDone();
                    }
                } catch (InterruptedException e) {
                    if (mode == TaskRecord.Mode.LINEAR) {
                        rec.cancel("被中断");
                    } else {
                        rec.fail("被中断");
                    }
                    Thread.currentThread().interrupt();
                } catch (RuntimeException e) {
                    rec.fail(String.valueOf(e));
                }
                // 执行路径只走一次。终态已保存，回传不依赖 isDone() 的二次判断。
                try {
                    if (mode == TaskRecord.Mode.LINEAR) {
                        deliverLinearResult(ctx, rec);
                    }
                } finally {
                    ctx.events.onEvent("bg.done", uid);
                }
            }
        };
        try {
            pool.submit(task);
        } catch (RuntimeException e) {
            rec.fail("后台任务派发失败: " + e);
            ctx.events.onEvent("bg.dispatchFail", String.valueOf(e));
            return ToolResult.err(call.id, call.name, rec.error());
        }

        ctx.events.onEvent("bg.dispatch", uid + " " + label);
        return ToolResult.ok(call.id, call.name,
                "后台任务已派发，task_uid=" + uid + "。用 query_task 查询结果。", uid);
    }

    private void deliverLinearResult(ToolContext ctx, TaskRecord rec) {
        rec.deliveryPending(null);
        if (ctx.taskDelivery == null) {
            rec.deliveryPending("未配置回传通道，请通过 query_task 查询已保存结果");
            rec.note(rec.deliveryError());
            return;
        }

        boolean deferred = ctx.taskDelivery.awaitsConsumption();
        int attempts = Math.max(1, ctx.config.deliveryMaxAttempts);
        for (int i = 1; i <= attempts; i++) {
            boolean accepted = false;
            try {
                accepted = ctx.taskDelivery.deliver(rec);
                if (!accepted) {
                    rec.deliveryPending("回传返回 false");
                }
            } catch (InterruptedException e) {
                rec.deliveryPending("回传被中断，最终结果已保留");
                Thread.currentThread().interrupt();
                return;
            } catch (Exception e) {
                rec.deliveryPending(String.valueOf(e));
            }
            // 接收已确认后，记录或事件异常不能被当作失败而再次投递。
            if (accepted) {
                if (deferred) {
                    rec.note("第 " + i + " 次回传已被接收方接受");
                    ctx.events.onEvent("bg.deliveryAccepted", rec.uid);
                } else {
                    rec.markDelivered();
                    rec.note("第 " + i + " 次回传成功");
                    ctx.events.onEvent("bg.deliveryOk", rec.uid);
                }
                return;
            }
            rec.note("第 " + i + " 次回传失败，最终结果已保留: " + rec.deliveryError());
            ctx.events.onEvent("bg.deliveryFail", rec.uid);
            if (i == attempts || Thread.currentThread().isInterrupted() || ctx.isAborted()) {
                break;
            }
            try {
                long delay = Math.min(4000L, 200L * (1L << Math.min(i, 4)));
                Thread.sleep(delay);
            } catch (InterruptedException e) {
                rec.deliveryPending("回传重试被中断，最终结果已保留");
                Thread.currentThread().interrupt();
                return;
            }
        }
        ctx.events.onEvent("bg.deliveryExhausted", rec.uid);
    }

    public void shutdown() {
        pool.shutdownNow();
    }
}

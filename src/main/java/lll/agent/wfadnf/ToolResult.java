package lll.agent.wfadnf;

/** 工具回执。content 会被原样塞回对话，所以它得是模型看得懂的文本。 */
public final class ToolResult {

    public final String callId;
    public final String name;
    public final String content;
    public final boolean error;
    /** 异步工具派发成功时带上任务 UID；同步工具为 null。 */
    public final String taskUid;

    private ToolResult(String callId, String name, String content, boolean error, String taskUid) {
        this.callId = callId;
        this.name = name;
        this.content = content;
        this.error = error;
        this.taskUid = taskUid;
    }

    public static ToolResult ok(String callId, String name, String content) {
        return new ToolResult(callId, name, content, false, null);
    }

    public static ToolResult ok(String callId, String name, String content, String taskUid) {
        return new ToolResult(callId, name, content, false, taskUid);
    }

    public static ToolResult err(String callId, String name, String content) {
        return new ToolResult(callId, name, content, true, null);
    }

    public static ToolResult of(ToolCall call, String content) {
        return ok(call.id, call.name, content);
    }

    /** 回喂给模型时的统一前缀，模型看到 "ERROR:" 就知道该换路子。 */
    public String render() {
        return (error ? "ERROR: " : "OK: ") + content;
    }

    @Override
    public String toString() {
        return name + " -> " + render();
    }
}

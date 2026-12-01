package lll.agent.wfadnf;

/**
 * 一个工具。
 *
 * <p>同步工具直接返回结果；异步工具（后台任务、子代理）返回一个带 taskUid 的回执，
 * 真正的结果通过 TaskStore 走回传链路，对应设计图 ② 和 ④。
 */
public interface Tool {

    ToolSchema schema();

    /** 是否异步派发。异步工具必须返回带 taskUid 的 ToolResult。 */
    default boolean isAsync() {
        return false;
    }

    /** 是否需要审批。 */
    default boolean requiresApproval() {
        return false;
    }

    ToolResult execute(ToolContext ctx, ToolCall call) throws Exception;
}

package lll.agent.wfadnf;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/** 一次 Agent 循环跑完的结果，对应设计图 ① 的“主代理循环运行结果”。 */
public final class RunResult {

    public enum Status {
        /** 模型不再要工具，正常收尾。 */
        COMPLETED,
        /** 步数用完。 */
        MAX_STEPS,
        /** 被中止。 */
        ABORTED,
        /** 出错且重试也救不回来。 */
        ERROR
    }

    public final Status status;
    public final String sessionId;
    public final String agentId;
    public final String output;
    public final String error;
    public final int steps;
    public final int retries;
    public final Usage usage;
    public final List<Message> messages;

    private RunResult(Status status, String sessionId, String agentId, String output,
                      String error, int steps, int retries, Usage usage, List<Message> messages) {
        this.status = status;
        this.sessionId = sessionId;
        this.agentId = agentId;
        this.output = output == null ? "" : output;
        this.error = error;
        this.steps = steps;
        this.retries = retries;
        this.usage = usage == null ? Usage.EMPTY : usage;
        this.messages = Collections.unmodifiableList(new ArrayList<Message>(messages));
    }

    public static RunResult completed(String sessionId, String agentId, String output,
                                      int steps, int retries, Usage usage, List<Message> messages) {
        return new RunResult(Status.COMPLETED, sessionId, agentId, output, null, steps, retries, usage, messages);
    }

    public static RunResult maxSteps(String sessionId, String agentId, String output,
                                     int steps, int retries, Usage usage, List<Message> messages) {
        return new RunResult(Status.MAX_STEPS, sessionId, agentId, output, null, steps, retries, usage, messages);
    }

    public static RunResult aborted(String sessionId, String agentId, List<Message> messages) {
        return new RunResult(Status.ABORTED, sessionId, agentId, "", "aborted", 0, 0, Usage.EMPTY, messages);
    }

    public static RunResult error(String sessionId, String agentId, String error,
                                  int steps, int retries, Usage usage, List<Message> messages) {
        return new RunResult(Status.ERROR, sessionId, agentId, "", error, steps, retries, usage, messages);
    }

    public boolean isOk() {
        return status == Status.COMPLETED;
    }

    @Override
    public String toString() {
        return "RunResult{" + status + ", steps=" + steps + ", retries=" + retries
                + ", usage=" + usage + ", output=" + (output.length() > 80 ? output.substring(0, 80) + "…" : output) + "}";
    }
}

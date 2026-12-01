package lll.agent.wfadnf;

import java.util.Map;

/** 工具审批相关的数据结构，对应设计图 ① 的审批链与 ④ 的“子代理工具审批者”。 */
public final class Approval {

    private Approval() {
    }

    public enum Decision {
        APPROVED,
        DENIED
    }

    /** 谁在审：主代理自己动手的，还是子代理代办的。 */
    public enum Requester {
        /** 主代理（depth == 0）发起的调用。 */
        USER,
        /** 子代理发起的调用，可能交给主代理审。 */
        MAIN_AGENT
    }

    public static final class Request {
        public final String agentId;
        public final int depth;
        public final boolean foreground;
        public final String toolName;
        public final Map<String, Object> arguments;
        public final Requester requester;

        public Request(String agentId, int depth, boolean foreground,
                       String toolName, Map<String, Object> arguments) {
            this.agentId = agentId;
            this.depth = depth;
            this.foreground = foreground;
            this.toolName = toolName;
            this.arguments = arguments;
            this.requester = depth == 0 ? Requester.USER : Requester.MAIN_AGENT;
        }

        @Override
        public String toString() {
            return "Approval{" + requester + " " + toolName + " by " + agentId + "}";
        }
    }

    /** 审批人。返回 null 表示“我审不了”，交给下一级。 */
    public interface Handler {
        Decision approve(Request request);
    }
}

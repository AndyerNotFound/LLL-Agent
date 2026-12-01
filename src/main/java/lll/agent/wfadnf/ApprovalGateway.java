package lll.agent.wfadnf;

import java.util.ArrayList;
import java.util.List;

/**
 * 审批网关。
 *
 * <p>设计图里审批有两个可能的人：用户，和主代理。
 * <ul>
 *   <li>主代理自己的工具调用 → 问用户；没有用户审批人就放行（AUTO 模式）。</li>
 *   <li>前台子代理的工具调用 → 直接问主代理，主代理审不了再回退给用户。</li>
 *   <li>后台子代理的工具调用 → 进“子代理任务审批列表”，由主代理在下一轮统一处理；
 *       回传失败同样回退给用户。</li>
 * </ul>
 */
public final class ApprovalGateway {

    /** 子代理的审批策略。 */
    public enum SubAgentPolicy {
        /** 子代理的工具调用直接放行。 */
        AUTO,
        /** 一律问主代理，主代理审不了再问用户。 */
        MAIN_AGENT,
        /** 一律问用户。 */
        USER
    }

    private final Approval.Handler userHandler;
    private final Approval.Handler mainAgentHandler;
    private final SubAgentPolicy subAgentPolicy;
    private final EventListener events;
    private final List<Approval.Request> inbox = new ArrayList<Approval.Request>();

    private ApprovalGateway(Builder b) {
        this.userHandler = b.userHandler;
        this.mainAgentHandler = b.mainAgentHandler;
        this.subAgentPolicy = b.subAgentPolicy;
        this.events = b.events;
    }

    public static Builder builder() {
        return new Builder();
    }

    public Approval.Decision decide(Approval.Request request) {
        events.onEvent("approval.request", request.toString());

        if (request.requester == Approval.Requester.USER) {
            return askUser(request);
        }

        switch (subAgentPolicy) {
            case AUTO:
                return Approval.Decision.APPROVED;
            case USER:
                return askUser(request);
            case MAIN_AGENT:
            default:
                Approval.Decision d = askMainAgent(request);
                if (d != null) {
                    return d;
                }
                // 主代理审不了 → 回退给用户
                events.onEvent("approval.fallback", "main agent could not decide, falling back to user");
                return askUser(request);
        }
    }

    private Approval.Decision askUser(Approval.Request request) {
        if (userHandler == null) {
            // 没有用户审批人时按放行处理，否则 Demo 根本跑不起来
            events.onEvent("approval.auto", "no user handler, auto-approve " + request.toolName);
            return Approval.Decision.APPROVED;
        }
        Approval.Decision d = userHandler.approve(request);
        events.onEvent("approval.user", String.valueOf(d));
        return d == null ? Approval.Decision.DENIED : d;
    }

    private Approval.Decision askMainAgent(Approval.Request request) {
        if (!request.foreground) {
            // 后台子代理的审批进队列，等主代理下一轮来收
            synchronized (inbox) {
                inbox.add(request);
            }
            events.onEvent("approval.queued", request.toolName + " → 子代理任务审批列表");
            return Approval.Decision.DENIED;
        }
        if (mainAgentHandler == null) {
            return null;
        }
        try {
            Approval.Decision d = mainAgentHandler.approve(request);
            events.onEvent("approval.main", String.valueOf(d));
            return d;
        } catch (RuntimeException e) {
            events.onEvent("approval.error", "main agent approval failed: " + e.getMessage());
            return null;
        }
    }

    /** 主代理收走积压的后台子代理审批请求。 */
    public List<Approval.Request> drainInbox() {
        synchronized (inbox) {
            List<Approval.Request> copy = new ArrayList<Approval.Request>(inbox);
            inbox.clear();
            return copy;
        }
    }

    public int pendingApprovals() {
        synchronized (inbox) {
            return inbox.size();
        }
    }

    public static final class Builder {
        private Approval.Handler userHandler;
        private Approval.Handler mainAgentHandler;
        private SubAgentPolicy subAgentPolicy = SubAgentPolicy.MAIN_AGENT;
        private EventListener events = EventListener.NOOP;

        public Builder userHandler(Approval.Handler v) { this.userHandler = v; return this; }
        public Builder mainAgentHandler(Approval.Handler v) { this.mainAgentHandler = v; return this; }
        public Builder subAgentPolicy(SubAgentPolicy v) { this.subAgentPolicy = v; return this; }
        public Builder events(EventListener v) { this.events = v == null ? EventListener.NOOP : v; return this; }

        public ApprovalGateway build() {
            return new ApprovalGateway(this);
        }
    }
}

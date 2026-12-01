package lll.agent.wfadnf;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/** 一条任务记录，存在 TaskStore 里。后台任务和子代理共用。 */
public final class TaskRecord {

    public enum Kind {
        /** 后台工具任务。 */
        BACKGROUND,
        /** 子代理。 */
        SUB_AGENT
    }

    public enum Mode {
        /** 线性任务：一直跑到结束。 */
        LINEAR,
        /** 轮询任务：由主代理反复查。 */
        POLL
    }

    public enum State {
        QUEUED,
        RUNNING,
        /** 已完成执行；是否回传成功另看 DeliveryState。 */
        COMPLETED,
        /** 旧任务路径沿用的状态；线性后台任务使用独立的 DeliveryState。 */
        DELIVERED,
        FAILED,
        CANCELLED
    }

    public enum DeliveryState {
        NOT_REQUESTED,
        PENDING,
        QUEUED,
        DELIVERED
    }

    public final String uid;
    public final Kind kind;
    public final Mode mode;
    public final String sessionId;
    public final String parentAgentId;
    public final String label;
    public final long createdAt;

    private volatile State state = State.QUEUED;
    private volatile String result = "";
    private volatile String error;
    private volatile boolean done;
    private volatile DeliveryState deliveryState = DeliveryState.NOT_REQUESTED;
    private volatile String deliveryError;
    private final List<String> events = Collections.synchronizedList(new ArrayList<String>());

    public TaskRecord(String uid, Kind kind, Mode mode, String sessionId,
                      String parentAgentId, String label) {
        this.uid = uid;
        this.kind = kind;
        this.mode = mode;
        this.sessionId = sessionId;
        this.parentAgentId = parentAgentId;
        this.label = label;
        this.createdAt = System.currentTimeMillis();
    }

    public State state() {
        return state;
    }

    public void state(State s) {
        this.state = s;
    }

    public String result() {
        return result;
    }

    public void result(String r) {
        this.result = r == null ? "" : r;
    }

    public String error() {
        return error;
    }

    public void fail(String e) {
        this.error = e;
        this.state = State.FAILED;
        this.done = true;
    }

    public void complete(String value) {
        result(value);
        this.error = null;
        this.state = State.COMPLETED;
        this.done = true;
    }

    public void cancel(String reason) {
        this.error = reason;
        this.state = State.CANCELLED;
        this.done = true;
    }

    public DeliveryState deliveryState() {
        return deliveryState;
    }

    public String deliveryError() {
        return deliveryError;
    }

    public void deliveryPending(String reason) {
        this.deliveryError = reason;
        this.deliveryState = DeliveryState.PENDING;
    }

    public void deliveryQueued() {
        this.deliveryError = null;
        this.deliveryState = DeliveryState.QUEUED;
    }

    /** 回传成功不修改执行终态，失败或取消的任务也可以成功回传。 */
    public void markDelivered() {
        this.deliveryError = null;
        this.deliveryState = DeliveryState.DELIVERED;
    }

    public boolean isDone() {
        return done;
    }

    public void markDone() {
        this.done = true;
    }

    public void note(String line) {
        events.add(line);
        if (events.size() > 200) {
            events.remove(0);
        }
    }

    public List<String> notes() {
        synchronized (events) {
            return new ArrayList<String>(events);
        }
    }

    public String summary() {
        return kind + "/" + mode + " " + uid + " [" + state + "] " + label
                + (deliveryState == DeliveryState.NOT_REQUESTED ? "" : " delivery=" + deliveryState)
                + (error == null ? "" : " err=" + error);
    }

    @Override
    public String toString() {
        return summary();
    }
}

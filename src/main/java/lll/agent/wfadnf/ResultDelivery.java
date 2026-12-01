package lll.agent.wfadnf;

/**
 * 结果回传，对应设计图里到处出现的“尝试回传 → 回传成功 / 回传失败”。
 *
 * <p>为什么要单独一层：主代理可能跑在后台线程，结果要交回用户所在的地方
 * （终端、UI 主线程、HTTP 响应）。这个交接会失败，失败要能重试、能清零计数。
 */
public interface ResultDelivery {

    /** 把结果送出去。抛异常或返回 false 都算失败。 */
    boolean deliver(String sessionId, RunResult result) throws Exception;

    /** 送一条流式增量。默认什么都不做。 */
    default void stream(String sessionId, String chunk) {
    }

    /** 终端里直接打印的实现，Demo 用。 */
    static ResultDelivery toStdout() {
        return new ResultDelivery() {
            @Override
            public boolean deliver(String sessionId, RunResult result) {
                System.out.println("[deliver] " + sessionId + " " + result.status + " " + result.output);
                return true;
            }

            @Override
            public void stream(String sessionId, String chunk) {
                System.out.print(chunk);
                System.out.flush();
            }
        };
    }
}

package lll.agent.wfadnf;

import java.util.concurrent.atomic.AtomicInteger;

/**
 * 重试判定，对应设计图 ⑤ 的“是否达成重试条件 S”。
 *
 * <p>三个条件与起来：没到最大重试次数 R、提供商没被锁、上下文没超门限。
 * 三个都满足才 S = 是，然后重试次数 +1。
 */
public final class RetryPolicy {

    /** 为什么不能重试。 */
    public enum Reason {
        /** 可以重试。 */
        OK,
        /** 达到最大重试次数 R。 */
        MAX_RETRIES,
        /** 提供商锁定（比如 401/403，再试也是白试）。 */
        PROVIDER_LOCKED,
        /** 上下文超门限，得先压缩。 */
        CONTEXT_LIMIT
    }

    public static final class Verdict {
        public final boolean retry;
        public final Reason reason;
        public final int attempt;

        Verdict(boolean retry, Reason reason, int attempt) {
            this.retry = retry;
            this.reason = reason;
            this.attempt = attempt;
        }

        @Override
        public String toString() {
            return (retry ? "S=YES" : "S=NO") + " (" + reason + ", attempt=" + attempt + ")";
        }
    }

    private final int maxRetries;
    private final int contextTokenLimit;
    private final AtomicInteger attempts = new AtomicInteger(0);
    private volatile boolean providerLocked;

    public RetryPolicy(int maxRetries, int contextTokenLimit) {
        this.maxRetries = maxRetries;
        this.contextTokenLimit = contextTokenLimit;
    }

    /** 遇到 401/403/模型不存在这类错误时调用，之后一律不重试。 */
    public void lockProvider(String why) {
        this.providerLocked = true;
    }

    public void unlockProvider() {
        this.providerLocked = false;
    }

    public boolean providerLocked() {
        return providerLocked;
    }

    public int attempts() {
        return attempts.get();
    }

    public void reset() {
        attempts.set(0);
    }

    /**
     * 判定一次失败要不要重试。
     *
     * @param contextTokens 当前上下文估算 token 数
     */
    public Verdict evaluate(int contextTokens) {
        if (providerLocked) {
            return new Verdict(false, Reason.PROVIDER_LOCKED, attempts.get());
        }
        if (contextTokens > contextTokenLimit) {
            return new Verdict(false, Reason.CONTEXT_LIMIT, attempts.get());
        }
        if (attempts.get() >= maxRetries) {
            return new Verdict(false, Reason.MAX_RETRIES, attempts.get());
        }
        int n = attempts.incrementAndGet();
        return new Verdict(true, Reason.OK, n);
    }

    /** 不消耗配额地问一句：还能不能再试。给上层做预判用。 */
    public boolean canRetry(int contextTokens) {
        return !providerLocked && contextTokens <= contextTokenLimit && attempts.get() < maxRetries;
    }
}

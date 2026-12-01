package lll.agent.wfadnf;

import java.util.List;
import java.util.Map;

/**
 * 模型调用口。整个引擎只认识这一个接口，所以换后端不动循环。
 *
 * <p>两个自带实现：
 * <ul>
 *   <li>{@link ScriptedLlmClient} —— 不联网，按剧本回话，用于自测和 Demo。</li>
 *   <li>{@link OpenAiCompatibleClient} —— 标准 /chat/completions，DeepSeek / OpenAI /
 *       Ollama / vLLM / 本地网关都能接。</li>
 * </ul>
 */
public interface LlmClient {

    /** 一次调用的完整回执。 */
    final class Reply {
        public final Message message;
        public final Usage usage;
        /** 服务端错误码，0 表示成功。 */
        public final int httpStatus;
        /** 错误分类，用于重试判定。 */
        public final Failure failure;

        public Reply(Message message, Usage usage, int httpStatus, Failure failure) {
            this.message = message == null ? Message.assistant("") : message;
            this.usage = usage == null ? Usage.EMPTY : usage;
            this.httpStatus = httpStatus;
            this.failure = failure;
        }

        public static Reply ok(Message message, Usage usage) {
            return new Reply(message, usage, 200, Failure.NONE);
        }

        public static Reply fail(Failure failure, String detail) {
            Reply r = new Reply(Message.assistant(detail == null ? "" : detail), Usage.EMPTY, 0, failure);
            return r;
        }

        public boolean isOk() {
            return failure == Failure.NONE;
        }
    }

    /** 失败分类，直接喂给 RetryPolicy。 */
    enum Failure {
        NONE,
        /** 网络抖了、超时，重试有意义。 */
        TRANSIENT,
        /** 限流，退避后重试。 */
        RATE_LIMIT,
        /** 鉴权/模型不存在，重试没意义，锁提供商。 */
        FATAL,
        /** 上下文超长，得先压缩。 */
        CONTEXT_OVERFLOW
    }

    Reply complete(List<Message> messages, List<Object> tools, AgentConfig config) throws Exception;
}

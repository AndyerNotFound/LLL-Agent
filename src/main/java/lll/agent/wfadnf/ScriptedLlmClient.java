package lll.agent.wfadnf;

import java.util.ArrayList;
import java.util.LinkedList;
import java.util.List;
import java.util.Queue;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * 剧本式模型：不联网，按预设序列回话。
 *
 * <p>自测和 Demo 靠它跑：要让循环走“工具 → 结果 → 再工具 → 收尾”，
 * 就把这几步写成剧本，循环会照常工作，只是不用付 token 钱。
 */
public final class ScriptedLlmClient implements LlmClient {

    /** 一步剧本。 */
    public interface Step {
        Reply reply(List<Message> messages, int callIndex);
    }

    private final Queue<Step> script = new LinkedList<Step>();
    private final AtomicInteger calls = new AtomicInteger(0);
    private final List<List<Message>> history = new ArrayList<List<Message>>();

    public ScriptedLlmClient then(Step step) {
        script.add(step);
        return this;
    }

    /** 追加一次纯文本回复（收尾用）。 */
    public ScriptedLlmClient thenSay(final String text) {
        return then((messages, idx) -> Reply.ok(Message.assistant(text), new Usage(100, 20)));
    }

    /** 追加一次带工具调用的回复。 */
    public ScriptedLlmClient thenCall(final String text, final ToolCall... calls) {
        return then((messages, idx) -> {
            List<ToolCall> list = new ArrayList<ToolCall>();
            for (ToolCall c : calls) {
                list.add(c);
            }
            return Reply.ok(Message.assistant(text, list), new Usage(120, 30));
        });
    }

    /** 追加一次失败。 */
    public ScriptedLlmClient thenFail(final Failure failure) {
        return then((messages, idx) -> Reply.fail(failure, "scripted failure " + failure));
    }

    public int callCount() {
        return calls.get();
    }

    public List<List<Message>> history() {
        return history;
    }

    @Override
    public Reply complete(List<Message> messages, List<Object> tools, AgentConfig config) {
        calls.incrementAndGet();
        history.add(new ArrayList<Message>(messages));
        Step step = script.poll();
        if (step == null) {
            // 剧本用完了就给个默认收尾，避免死循环
            return Reply.ok(Message.assistant("(剧本结束)"), new Usage(10, 5));
        }
        return step.reply(messages, calls.get());
    }
}

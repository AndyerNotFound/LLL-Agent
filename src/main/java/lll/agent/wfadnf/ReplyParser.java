package lll.agent.wfadnf;

import java.util.ArrayList;
import java.util.List;
import java.util.Map;

/**
 * 把 /chat/completions 的**非流式**响应体解析成 {@link LlmClient.Reply}。
 *
 * <p>单独抽出来的理由：流式读取器（{@link ChatStreamReader}）在遇到「对方根本
 * 没按 SSE 回」的端点时，需要拿整段原文回退到这条解析路径。两边共用一份，
 * 免得 tool_calls 的 wire 格式在两处各写一遍、改一处漏一处。
 */
public final class ReplyParser {

    private ReplyParser() {
    }

    /** @throws Json.JsonException 响应体不是合法 JSON */
    public static LlmClient.Reply fromJson(String text) {
        Map<String, Object> root = Json.parseObject(text);
        List<Object> choices = Json.asList(root.get("choices"));
        if (choices.isEmpty()) {
            return LlmClient.Reply.fail(LlmClient.Failure.TRANSIENT, "响应里没有 choices");
        }
        Map<String, Object> choice = Json.asMap(choices.get(0));
        Map<String, Object> msg = Json.asMap(choice.get("message"));

        String content = msg.get("content") == null ? "" : String.valueOf(msg.get("content"));
        List<ToolCall> calls = new ArrayList<ToolCall>();
        for (Object o : Json.asList(msg.get("tool_calls"))) {
            calls.add(ToolCall.fromWire(Json.asMap(o)));
        }

        Usage usage = Usage.EMPTY;
        Object usageObj = root.get("usage");
        if (usageObj instanceof Map) {
            Map<String, Object> u = Json.asMap(usageObj);
            usage = new Usage(Json.integer(u, "prompt_tokens", 0),
                    Json.integer(u, "completion_tokens", 0));
        }
        return LlmClient.Reply.ok(Message.assistant(content, calls), usage);
    }
}

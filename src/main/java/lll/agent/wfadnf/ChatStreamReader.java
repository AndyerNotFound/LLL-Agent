package lll.agent.wfadnf;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.Reader;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * 把 `/chat/completions` 的 SSE 流读成一次完整回执。
 *
 * <p>流式的意义不在省带宽，在**首字延迟**：CLI 里模型吐出第一个字就能看见，
 * 而不是盯着空屏等十秒。代价是增量拼装：
 *
 * <ul>
 *   <li>{@code delta.content} 是一段一段的，直接 append。</li>
 *   <li>{@code delta.tool_calls} 是**按 index 分片**的 —— 同一个调用的 id / name
 *       只在第一片出现，arguments 是逐字切开的字符串。必须按 index 聚合后再
 *       parse，否则模型给一个 {@code {"path":"a.txt"}} 会被切成十几个非法片段，
 *       工具层拿到的参数就永远是空的。</li>
 *   <li>{@code usage} 只在开了 {@code stream_options.include_usage} 时出现在最后
 *       一片，而那一片的 {@code choices} 是空数组 —— 不能因为 choices 空就 return。</li>
 * </ul>
 *
 * <p>不碰网络，喂一个 {@link java.io.StringReader} 就能测。
 */
public final class ChatStreamReader {

    private ChatStreamReader() {
    }

    /**
     * @param reader SSE 文本来源
     * @param sink   增量回调，可为 null
     * @return 完整回执；流里一条 data 都没有时按非流式响应体回退解析
     */
    public static LlmClient.Reply read(Reader reader, LlmClient.DeltaSink sink) throws IOException {
        BufferedReader br = new BufferedReader(reader);
        StringBuilder content = new StringBuilder();
        StringBuilder raw = new StringBuilder();
        Map<Integer, PartialCall> calls = new LinkedHashMap<Integer, PartialCall>();
        Usage usage = Usage.EMPTY;
        boolean sawData = false;

        String line;
        while ((line = br.readLine()) != null) {
            raw.append(line).append('\n');
            if (line.isEmpty() || line.charAt(0) == ':') {
                // 空行是 SSE 的事件分隔符，冒号开头是注释 / 心跳
                continue;
            }
            if (!line.startsWith("data:")) {
                // event: / id: / retry: 这几个字段本协议用不到
                continue;
            }
            String payload = line.substring(5).trim();
            if (payload.isEmpty()) {
                continue;
            }
            sawData = true;
            if ("[DONE]".equals(payload)) {
                break;
            }

            Map<String, Object> chunk;
            try {
                chunk = Json.parseObject(payload);
            } catch (RuntimeException e) {
                // 单片坏掉不该毁掉整轮，后面还有
                continue;
            }

            Object usageObj = chunk.get("usage");
            if (usageObj instanceof Map) {
                Map<String, Object> u = Json.asMap(usageObj);
                usage = new Usage(Json.integer(u, "prompt_tokens", 0),
                        Json.integer(u, "completion_tokens", 0));
            }

            List<Object> choices = Json.asList(chunk.get("choices"));
            if (choices.isEmpty()) {
                continue;
            }
            Map<String, Object> delta = Json.asMap(Json.asMap(choices.get(0)).get("delta"));

            Object piece = delta.get("content");
            if (piece != null) {
                String text = String.valueOf(piece);
                if (!text.isEmpty()) {
                    content.append(text);
                    if (sink != null) {
                        sink.onDelta(text);
                    }
                }
            }

            for (Object o : Json.asList(delta.get("tool_calls"))) {
                Map<String, Object> tc = Json.asMap(o);
                int index = Json.integer(tc, "index", calls.size());
                PartialCall pc = calls.get(Integer.valueOf(index));
                if (pc == null) {
                    pc = new PartialCall();
                    calls.put(Integer.valueOf(index), pc);
                }
                String id = tc.get("id") == null ? null : String.valueOf(tc.get("id"));
                if (id != null && !id.isEmpty()) {
                    pc.id = id;
                }
                Map<String, Object> fn = Json.asMap(tc.get("function"));
                String name = fn.get("name") == null ? null : String.valueOf(fn.get("name"));
                if (name != null && !name.isEmpty()) {
                    pc.name = name;
                }
                Object args = fn.get("arguments");
                if (args != null) {
                    pc.arguments.append(String.valueOf(args));
                }
            }
        }

        if (!sawData) {
            // 端点忽略了 stream:true，直接回了完整 JSON。回退到非流式解析，
            // 否则接 Ollama 这类老端点会得到一条空回复。
            String whole = raw.toString().trim();
            if (whole.isEmpty()) {
                return LlmClient.Reply.fail(LlmClient.Failure.TRANSIENT, "流式响应为空");
            }
            try {
                LlmClient.Reply fallback = ReplyParser.fromJson(whole);
                String text = fallback.message.content;
                if (sink != null && text != null && !text.isEmpty()) {
                    sink.onDelta(text);
                }
                return fallback;
            } catch (RuntimeException e) {
                return LlmClient.Reply.fail(LlmClient.Failure.TRANSIENT,
                        "既不是 SSE 也不是合法 JSON: " + e.getMessage());
            }
        }

        List<ToolCall> toolCalls = new ArrayList<ToolCall>();
        for (Map.Entry<Integer, PartialCall> e : calls.entrySet()) {
            PartialCall pc = e.getValue();
            toolCalls.add(ToolCall.parse(
                    pc.id == null ? "call_" + e.getKey() : pc.id,
                    pc.name == null ? "unknown" : pc.name,
                    pc.arguments.toString()));
        }
        return LlmClient.Reply.ok(Message.assistant(content.toString(), toolCalls), usage);
    }

    /** 一个正在拼装的工具调用。 */
    private static final class PartialCall {
        String id;
        String name;
        final StringBuilder arguments = new StringBuilder();
    }
}

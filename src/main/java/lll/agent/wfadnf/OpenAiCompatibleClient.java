package lll.agent.wfadnf;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;

/**
 * 标准 /chat/completions 客户端。
 *
 * <p>只用 java.net.HttpURLConnection：Android、Termux、桌面 JVM 都有，
 * 不引入 OkHttp / HttpClient（后者在 Android 上要 API 24+，还会多一个包）。
 */
public final class OpenAiCompatibleClient implements LlmClient {

    private final String endpoint;
    private final String apiKey;
    private final String model;
    private final int timeoutMillis;

    public OpenAiCompatibleClient(String baseUrl, String apiKey, String model) {
        this(baseUrl, apiKey, model, 120_000);
    }

    public OpenAiCompatibleClient(String baseUrl, String apiKey, String model, int timeoutMillis) {
        String base = baseUrl.endsWith("/") ? baseUrl.substring(0, baseUrl.length() - 1) : baseUrl;
        this.endpoint = base.endsWith("/chat/completions") ? base : base + "/chat/completions";
        this.apiKey = apiKey;
        this.model = model;
        this.timeoutMillis = timeoutMillis;
    }

    @Override
    public Reply complete(List<Message> messages, List<Object> tools, AgentConfig config) {
        Map<String, Object> body = Json.obj(
                "model", model,
                "messages", wireMessages(messages),
                "stream", false);
        if (tools != null && !tools.isEmpty()) {
            body.put("tools", tools);
            body.put("tool_choice", "auto");
        }

        HttpURLConnection conn = null;
        try {
            conn = (HttpURLConnection) new URL(endpoint).openConnection();
            conn.setRequestMethod("POST");
            conn.setConnectTimeout(Math.min(timeoutMillis, 20_000));
            conn.setReadTimeout(timeoutMillis);
            conn.setDoOutput(true);
            conn.setRequestProperty("Content-Type", "application/json; charset=utf-8");
            if (apiKey != null && !apiKey.isEmpty()) {
                conn.setRequestProperty("Authorization", "Bearer " + apiKey);
            }

            byte[] payload = Json.write(body).getBytes(StandardCharsets.UTF_8);
            try (OutputStream out = conn.getOutputStream()) {
                out.write(payload);
            }

            int status = conn.getResponseCode();
            String text = read(status >= 400 ? conn.getErrorStream() : conn.getInputStream());

            if (status >= 400) {
                return Reply.fail(classify(status, text),
                        "HTTP " + status + ": " + abbreviate(text, 500));
            }
            return parseReply(text);
        } catch (java.net.SocketTimeoutException e) {
            return Reply.fail(Failure.TRANSIENT, "请求超时: " + e.getMessage());
        } catch (IOException e) {
            return Reply.fail(Failure.TRANSIENT, "网络错误: " + e.getMessage());
        } catch (RuntimeException e) {
            return Reply.fail(Failure.TRANSIENT, "响应解析失败: " + e.getMessage());
        } finally {
            if (conn != null) {
                conn.disconnect();
            }
        }
    }

    private List<Object> wireMessages(List<Message> messages) {
        List<Object> list = new ArrayList<Object>();
        for (Message m : messages) {
            list.add(m.toWire());
        }
        return list;
    }

    private Reply parseReply(String text) {
        Map<String, Object> root = Json.parseObject(text);
        List<Object> choices = Json.asList(root.get("choices"));
        if (choices.isEmpty()) {
            return Reply.fail(Failure.TRANSIENT, "响应里没有 choices");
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
        return Reply.ok(Message.assistant(content, calls), usage);
    }

    /** 把 HTTP 状态码翻译成重试语义。 */
    private static Failure classify(int status, String body) {
        if (status == 401 || status == 403 || status == 404) {
            return Failure.FATAL;
        }
        if (status == 429) {
            return Failure.RATE_LIMIT;
        }
        String lower = body == null ? "" : body.toLowerCase();
        if (lower.contains("context_length") || lower.contains("too many tokens")
                || lower.contains("maximum context")) {
            return Failure.CONTEXT_OVERFLOW;
        }
        if (status >= 500) {
            return Failure.TRANSIENT;
        }
        return Failure.TRANSIENT;
    }

    private static String read(InputStream in) throws IOException {
        if (in == null) {
            return "";
        }
        try (InputStream is = in; ByteArrayOutputStream bos = new ByteArrayOutputStream()) {
            byte[] buf = new byte[8192];
            int n;
            while ((n = is.read(buf)) != -1) {
                bos.write(buf, 0, n);
            }
            return new String(bos.toByteArray(), StandardCharsets.UTF_8);
        }
    }

    private static String abbreviate(String s, int max) {
        if (s == null) {
            return "";
        }
        return s.length() <= max ? s : s.substring(0, max) + "…";
    }
}

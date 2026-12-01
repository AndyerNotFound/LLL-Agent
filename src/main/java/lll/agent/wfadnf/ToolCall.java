package lll.agent.wfadnf;

import java.util.LinkedHashMap;
import java.util.Map;

/** 模型请求的一次工具调用。arguments 是已经解析好的对象，省得每个工具自己再 parse。 */
public final class ToolCall {

    public final String id;
    public final String name;
    public final Map<String, Object> arguments;
    /** 原始参数字符串，解析失败时保留原文，便于把错误回喂给模型。 */
    public final String rawArguments;

    public ToolCall(String id, String name, Map<String, Object> arguments, String rawArguments) {
        this.id = id;
        this.name = name;
        this.arguments = arguments == null ? new LinkedHashMap<String, Object>() : arguments;
        this.rawArguments = rawArguments;
    }

    public static ToolCall of(String id, String name, Map<String, Object> args) {
        return new ToolCall(id, name, args, Json.write(args));
    }

    /** 解析模型给的参数串；坏 JSON 不抛异常，退化成空参数 + 保留原文。 */
    public static ToolCall parse(String id, String name, String rawArguments) {
        Map<String, Object> args = new LinkedHashMap<String, Object>();
        String raw = rawArguments == null ? "" : rawArguments.trim();
        if (!raw.isEmpty()) {
            try {
                args = Json.parseObject(raw);
            } catch (RuntimeException ignored) {
                args = new LinkedHashMap<String, Object>();
            }
        }
        return new ToolCall(id, name, args, raw);
    }

    public boolean argumentsValid() {
        String raw = rawArguments == null ? "" : rawArguments.trim();
        if (raw.isEmpty()) {
            return true;
        }
        try {
            Json.parse(raw);
            return true;
        } catch (RuntimeException e) {
            return false;
        }
    }

    public Map<String, Object> toWire() {
        Map<String, Object> fn = Json.obj("name", name, "arguments", Json.write(arguments));
        return Json.obj("id", id, "type", "function", "function", fn);
    }

    public static ToolCall fromWire(Map<String, Object> m) {
        Map<String, Object> fn = Json.asMap(m.get("function"));
        String id = Json.string(m, "id", "call_" + Integer.toHexString(hashOf(m)));
        String name = Json.string(fn, "name", "unknown");
        Object argsObj = fn.get("arguments");
        String raw = argsObj == null ? "" : (argsObj instanceof String ? (String) argsObj : Json.write(argsObj));
        return parse(id, name, raw);
    }

    private static int hashOf(Map<String, Object> m) {
        Object n = m.get("function");
        return n == null ? 0 : n.hashCode();
    }

    @Override
    public String toString() {
        return name + "(" + Json.write(arguments) + ")";
    }
}

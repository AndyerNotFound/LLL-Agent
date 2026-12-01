package lll.agent.wfadnf;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Map;

/** 一条对话消息。与 OpenAI / Anthropic 的通用形状一致，序列化时按需转换。 */
public final class Message {

    public enum Role {
        SYSTEM, USER, ASSISTANT, TOOL;

        public String wire() {
            return name().toLowerCase();
        }
    }

    public final Role role;
    public String content;
    public List<ToolCall> toolCalls;
    /** TOOL 消息专用：对应哪一次工具调用。 */
    public String toolCallId;
    /** TOOL 消息专用：工具名，方便日志与压缩摘要。 */
    public String toolName;

    private Message(Role role, String content, List<ToolCall> toolCalls, String toolCallId, String toolName) {
        this.role = role;
        this.content = content;
        this.toolCalls = toolCalls == null ? new ArrayList<ToolCall>() : toolCalls;
        this.toolCallId = toolCallId;
        this.toolName = toolName;
    }

    public static Message system(String text) {
        return new Message(Role.SYSTEM, text, null, null, null);
    }

    public static Message user(String text) {
        return new Message(Role.USER, text, null, null, null);
    }

    public static Message assistant(String text) {
        return new Message(Role.ASSISTANT, text, null, null, null);
    }

    public static Message assistant(String text, List<ToolCall> calls) {
        return new Message(Role.ASSISTANT, text, calls, null, null);
    }

    public static Message tool(ToolResult result) {
        return new Message(Role.TOOL, result.content, null, result.callId, result.name);
    }

    public static Message tool(String callId, String name, String text) {
        return new Message(Role.TOOL, text, null, callId, name);
    }

    public boolean hasToolCalls() {
        return toolCalls != null && !toolCalls.isEmpty();
    }

    public List<ToolCall> toolCallsOrEmpty() {
        return toolCalls == null ? Collections.<ToolCall>emptyList() : toolCalls;
    }

    public Map<String, Object> toWire() {
        Map<String, Object> m = Json.obj("role", role.wire());
        if (content != null) {
            m.put("content", content);
        }
        if (role == Role.TOOL) {
            m.put("tool_call_id", toolCallId);
            if (toolName != null) {
                m.put("name", toolName);
            }
        }
        if (hasToolCalls()) {
            List<Object> calls = new ArrayList<Object>();
            for (ToolCall c : toolCalls) {
                calls.add(c.toWire());
            }
            m.put("tool_calls", calls);
        }
        return m;
    }

    public static Message fromWire(Map<String, Object> m) {
        String roleText = Json.string(m, "role", "user");
        Role role = Role.USER;
        for (Role r : Role.values()) {
            if (r.wire().equals(roleText)) {
                role = r;
            }
        }
        String text = m.get("content") == null ? null : String.valueOf(m.get("content"));
        List<ToolCall> calls = new ArrayList<ToolCall>();
        for (Object o : Json.asList(m.get("tool_calls"))) {
            calls.add(ToolCall.fromWire(Json.asMap(o)));
        }
        return new Message(role, text, calls,
                m.get("tool_call_id") == null ? null : String.valueOf(m.get("tool_call_id")),
                m.get("name") == null ? null : String.valueOf(m.get("name")));
    }

    @Override
    public String toString() {
        if (role == Role.TOOL) {
            return "[" + role.wire() + " " + toolName + "] " + content;
        }
        if (hasToolCalls()) {
            return "[" + role.wire() + "] " + content + " +" + toolCalls.size() + " tool_call(s)";
        }
        return "[" + role.wire() + "] " + content;
    }
}

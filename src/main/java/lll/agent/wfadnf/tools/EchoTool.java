package lll.agent.wfadnf.tools;

import java.util.Map;

import lll.agent.wfadnf.Json;
import lll.agent.wfadnf.Tool;
import lll.agent.wfadnf.ToolCall;
import lll.agent.wfadnf.ToolContext;
import lll.agent.wfadnf.ToolResult;
import lll.agent.wfadnf.ToolSchema;

/** 最小工具，用来验证整条链路。 */
public final class EchoTool implements Tool {

    private final ToolSchema schema;

    public EchoTool() {
        this.schema = new ToolSchema("echo", "原样回显给定文本，用于连通性验证",
                Json.obj("type", "object",
                        "properties", Json.obj("text", Json.obj("type", "string", "description", "要回显的文本")),
                        "required", Json.arr("text")));
    }

    @Override
    public ToolSchema schema() {
        return schema;
    }

    @Override
    public ToolResult execute(ToolContext ctx, ToolCall call) {
        String text = Json.string(call.arguments, "text", "");
        return ToolResult.ok(call.id, call.name, text);
    }
}

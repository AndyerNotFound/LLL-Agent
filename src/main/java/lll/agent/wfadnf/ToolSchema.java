package lll.agent.wfadnf;

import java.util.Map;

/** 工具的对外声明（名字 / 描述 / JSON Schema 参数），直接喂给 LLM 的 tools 字段。 */
public final class ToolSchema {

    public final String name;
    public final String description;
    public final Map<String, Object> parameters;

    public ToolSchema(String name, String description, Map<String, Object> parameters) {
        this.name = name;
        this.description = description;
        this.parameters = parameters;
    }

    public Map<String, Object> toWire() {
        return Json.obj(
                "type", "function",
                "function", Json.obj(
                        "name", name,
                        "description", description,
                        "parameters", parameters));
    }
}

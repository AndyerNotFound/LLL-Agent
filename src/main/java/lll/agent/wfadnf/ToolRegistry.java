package lll.agent.wfadnf;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/** 工具表。对应设计图里的“工具是否存在”。 */
public final class ToolRegistry {

    private final Map<String, Tool> tools = new LinkedHashMap<String, Tool>();

    public ToolRegistry register(Tool tool) {
        tools.put(tool.schema().name, tool);
        return this;
    }

    public Tool get(String name) {
        return tools.get(name);
    }

    public boolean contains(String name) {
        return tools.containsKey(name);
    }

    public List<String> names() {
        return new ArrayList<String>(tools.keySet());
    }

    public List<Object> toWire() {
        List<Object> list = new ArrayList<Object>();
        for (Tool t : tools.values()) {
            list.add(t.schema().toWire());
        }
        return list;
    }

    public int size() {
        return tools.size();
    }
}

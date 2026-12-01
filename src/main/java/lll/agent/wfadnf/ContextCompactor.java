package lll.agent.wfadnf;

import java.util.ArrayList;
import java.util.List;

/**
 * 上下文限制与压缩，对应设计图 ⑥。
 *
 * <p>流程：拿到 Usage → 超门限？→ 超了就提醒用户 → 看有没有前台任务在跑
 * （有就先别动，压缩会把正在用的历史抽走）→ 自动压缩开了就压，没开就只提醒。
 */
public final class ContextCompactor {

    /** 估算一条消息的 token。够用就行：英文约 4 字符 1 token，中文按 1 字符 1 token 估。 */
    public static int estimateTokens(String text) {
        if (text == null || text.isEmpty()) {
            return 0;
        }
        int ascii = 0;
        int wide = 0;
        for (int i = 0; i < text.length(); i++) {
            if (text.charAt(i) < 0x80) {
                ascii++;
            } else {
                wide++;
            }
        }
        return ascii / 4 + wide;
    }

    public static int estimateTokens(List<Message> messages) {
        int total = 0;
        for (Message m : messages) {
            total += 4; // 角色与分隔符的固定开销
            total += estimateTokens(m.content);
            for (ToolCall c : m.toolCallsOrEmpty()) {
                total += estimateTokens(c.name) + estimateTokens(c.rawArguments);
            }
        }
        return total;
    }

    public static final class Plan {
        public final boolean overLimit;
        public final boolean shouldCompact;
        public final boolean blockedByForeground;
        public final String note;
        public final List<Message> compacted;

        Plan(boolean overLimit, boolean shouldCompact, boolean blockedByForeground,
             String note, List<Message> compacted) {
            this.overLimit = overLimit;
            this.shouldCompact = shouldCompact;
            this.blockedByForeground = blockedByForeground;
            this.note = note;
            this.compacted = compacted;
        }
    }

    private final AgentConfig config;

    public ContextCompactor(AgentConfig config) {
        this.config = config;
    }

    /**
     * 算出这次要不要压缩。
     *
     * @param messages    当前对话
     * @param usage       最近一次模型返回的用量，可能为 null
     * @param foregroundRunning 是否有正在运行的前台任务
     */
    public Plan plan(List<Message> messages, Usage usage, boolean foregroundRunning) {
        int estimated = estimateTokens(messages);
        int actual = usage == null ? 0 : usage.promptTokens;
        int tokens = Math.max(estimated, actual);

        if (tokens <= config.contextTokenLimit) {
            return new Plan(false, false, false, "上下文 " + tokens + "/" + config.contextTokenLimit, messages);
        }

        String note = "上下文 " + tokens + " 超过门限 " + config.contextTokenLimit + "，需要提醒用户";
        if (foregroundRunning) {
            // 有前台任务在跑，压缩会把它正在用的历史抽掉，先等它结束
            return new Plan(true, false, true, note + "；但有前台任务在跑，暂不压缩", messages);
        }
        if (!config.autoCompact) {
            return new Plan(true, false, false, note + "；自动压缩未启用", messages);
        }
        return new Plan(true, true, false, note + "；执行自动压缩", compact(messages));
    }

    /**
     * 压缩：保留 system 与最近 N 条，中间的折叠成一条摘要。
     *
     * <p>折叠时不丢工具名和关键数字，只是把原文压成一行行索引，
     * 这样模型还知道“之前干过什么”，不至于从零开始。
     */
    public List<Message> compact(List<Message> messages) {
        List<Message> out = new ArrayList<Message>();
        if (messages.isEmpty()) {
            return out;
        }

        int keep = Math.min(config.keepRecentMessages, messages.size());
        int splitAt = messages.size() - keep;

        // 边界对齐：不能让 tool 消息跟它的 assistant(tool_calls) 分家，
        // 否则压缩完的消息序列对真实 API 是非法的。往前退到 assistant 之前。
        while (splitAt > 0 && messages.get(splitAt).role == Message.Role.TOOL) {
            splitAt--;
        }

        // 头部：system 全部保留
        int i = 0;
        while (i < splitAt && messages.get(i).role == Message.Role.SYSTEM) {
            out.add(messages.get(i));
            i++;
        }

        // 中间：折叠成摘要
        if (i < splitAt) {
            StringBuilder sb = new StringBuilder();
            sb.append("[历史摘要] 以下 ").append(splitAt - i).append(" 条较早消息已压缩：\n");
            int toolCalls = 0;
            int toolErrors = 0;
            List<String> names = new ArrayList<String>();
            for (int k = i; k < splitAt; k++) {
                Message m = messages.get(k);
                for (ToolCall c : m.toolCallsOrEmpty()) {
                    toolCalls++;
                    if (!names.contains(c.name)) {
                        names.add(c.name);
                    }
                }
                if (m.role == Message.Role.TOOL && m.content != null && m.content.startsWith("ERROR")) {
                    toolErrors++;
                }
                sb.append("- ").append(m.role.wire());
                if (m.content != null && !m.content.isEmpty()) {
                    sb.append(": ").append(abbreviate(m.content, 160));
                }
                if (m.hasToolCalls()) {
                    sb.append(" -> ").append(m.toolCalls.size()).append(" 次工具调用");
                }
                sb.append('\n');
            }
            sb.append("[摘要统计] 工具调用 ").append(toolCalls).append(" 次");
            if (toolErrors > 0) {
                sb.append("，其中失败 ").append(toolErrors).append(" 次");
            }
            if (!names.isEmpty()) {
                sb.append("；涉及工具：").append(String.join(", ", names));
            }
            out.add(Message.system(sb.toString()));
        }

        // 尾部：最近 N 条原样保留
        for (int k = splitAt; k < messages.size(); k++) {
            out.add(messages.get(k));
        }
        return out;
    }

    private static String abbreviate(String s, int max) {
        String oneLine = s.replace('\n', ' ').replace('\r', ' ');
        if (oneLine.length() <= max) {
            return oneLine;
        }
        return oneLine.substring(0, max) + "…";
    }
}

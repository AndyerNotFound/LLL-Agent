package lll.agent.wfadnf;

/** 一次模型调用的用量，对应设计图 ⑥ 的“返回 Usage”。 */
public final class Usage {

    public static final Usage EMPTY = new Usage(0, 0);

    public final int promptTokens;
    public final int completionTokens;

    public Usage(int promptTokens, int completionTokens) {
        this.promptTokens = promptTokens;
        this.completionTokens = completionTokens;
    }

    public int totalTokens() {
        return promptTokens + completionTokens;
    }

    public Usage plus(Usage other) {
        if (other == null) {
            return this;
        }
        return new Usage(promptTokens + other.promptTokens, completionTokens + other.completionTokens);
    }

    @Override
    public String toString() {
        return promptTokens + "+" + completionTokens + "=" + totalTokens();
    }
}

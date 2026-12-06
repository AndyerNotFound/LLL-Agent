package lll.agent.wfadnf.cli;

/**
 * 终端着色与光标控制。
 *
 * <p>三条规矩：
 * <ul>
 *   <li>不是 TTY（被重定向进文件、被 CI 抓走）时全部退化成纯文本，
 *       否则日志里全是 {@code ^[[36m}。</li>
 *   <li>设了 {@code NO_COLOR} 环境变量时同理（no-color.org 的事实标准）。</li>
 *   <li>老 Windows 控制台对 ANSI 支持不全，但只要不是 TTY 就不发转义序列，
 *       已经足够安全。</li>
 * </ul>
 */
public final class Ansi {

    private final boolean color;
    private final boolean interactive;

    public Ansi(boolean interactive) {
        this.interactive = interactive;
        this.color = interactive && System.getenv("NO_COLOR") == null;
    }

    /** 显式指定：测试里要可控，不想受跑测试的终端影响。 */
    public Ansi(boolean interactive, boolean color) {
        this.interactive = interactive;
        this.color = color;
    }

    public boolean color() {
        return color;
    }

    public boolean interactive() {
        return interactive;
    }

    private String wrap(int code, String s) {
        if (!color || s == null) {
            return s == null ? "" : s;
        }
        return "\u001b[" + code + "m" + s + "\u001b[0m";
    }

    public String dim(String s) {
        return wrap(2, s);
    }

    public String bold(String s) {
        return wrap(1, s);
    }

    public String cyan(String s) {
        return wrap(36, s);
    }

    public String green(String s) {
        return wrap(32, s);
    }

    public String yellow(String s) {
        return wrap(33, s);
    }

    public String red(String s) {
        return wrap(31, s);
    }

    public String magenta(String s) {
        return wrap(35, s);
    }
}

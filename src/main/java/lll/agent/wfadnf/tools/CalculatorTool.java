package lll.agent.wfadnf.tools;

import java.util.Map;

import lll.agent.wfadnf.Json;
import lll.agent.wfadnf.Tool;
import lll.agent.wfadnf.ToolCall;
import lll.agent.wfadnf.ToolContext;
import lll.agent.wfadnf.ToolResult;
import lll.agent.wfadnf.ToolSchema;

/**
 * 四则运算工具。
 *
 * <p>自己写递归下降而不是用 ScriptEngine：Android 上没有 Nashorn，
 * 用脚本引擎会在部分平台上直接不可用。
 */
public final class CalculatorTool implements Tool {

    private final ToolSchema schema;

    public CalculatorTool() {
        this.schema = new ToolSchema("calc", "计算一个四则运算表达式，支持 + - * / 与括号",
                Json.obj("type", "object",
                        "properties", Json.obj(
                                "expression", Json.obj("type", "string", "description", "例如 (1+2)*3/4")),
                        "required", Json.arr("expression")));
    }

    @Override
    public ToolSchema schema() {
        return schema;
    }

    @Override
    public ToolResult execute(ToolContext ctx, ToolCall call) {
        String expr = Json.string(call.arguments, "expression", "");
        if (expr.trim().isEmpty()) {
            return ToolResult.err(call.id, call.name, "expression 不能为空");
        }
        try {
            double v = new Parser(expr).parse();
            String text = (v == Math.rint(v) && Math.abs(v) < 1e15)
                    ? String.valueOf((long) v) : String.valueOf(v);
            return ToolResult.ok(call.id, call.name, expr + " = " + text);
        } catch (RuntimeException e) {
            return ToolResult.err(call.id, call.name, "表达式无法计算: " + e.getMessage());
        }
    }

    /** 递归下降：expr := term (('+'|'-') term)* ; term := factor (('*'|'/') factor)* */
    private static final class Parser {
        private final String s;
        private int i;

        Parser(String s) {
            this.s = s;
        }

        double parse() {
            double v = expr();
            skip();
            if (i < s.length()) {
                throw new IllegalArgumentException("多余字符 '" + s.charAt(i) + "'");
            }
            return v;
        }

        private double expr() {
            double v = term();
            while (true) {
                skip();
                if (eat('+')) {
                    v += term();
                } else if (eat('-')) {
                    v -= term();
                } else {
                    return v;
                }
            }
        }

        private double term() {
            double v = factor();
            while (true) {
                skip();
                if (eat('*')) {
                    v *= factor();
                } else if (eat('/')) {
                    double d = factor();
                    if (d == 0) {
                        throw new ArithmeticException("除以零");
                    }
                    v /= d;
                } else {
                    return v;
                }
            }
        }

        private double factor() {
            skip();
            if (eat('-')) {
                return -factor();
            }
            if (eat('+')) {
                return factor();
            }
            if (eat('(')) {
                double v = expr();
                skip();
                if (!eat(')')) {
                    throw new IllegalArgumentException("缺少右括号");
                }
                return v;
            }
            int start = i;
            while (i < s.length() && (Character.isDigit(s.charAt(i)) || s.charAt(i) == '.')) {
                i++;
            }
            if (start == i) {
                throw new IllegalArgumentException(i >= s.length() ? "表达式意外结束" : "无法识别的字符");
            }
            return Double.parseDouble(s.substring(start, i));
        }

        private boolean eat(char c) {
            skip();
            if (i < s.length() && s.charAt(i) == c) {
                i++;
                return true;
            }
            return false;
        }

        private void skip() {
            while (i < s.length() && Character.isWhitespace(s.charAt(i))) {
                i++;
            }
        }
    }
}

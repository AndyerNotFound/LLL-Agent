package lll.agent.wfadnf;

/**
 * 运行事件出口。终端里打成一行日志，Android 里接到 Logcat 或 UI，
 * 测试里收集起来做断言。核心代码不认识任何具体平台。
 */
public interface EventListener {

    EventListener NOOP = new EventListener() {
        @Override
        public void onEvent(String kind, String detail) {
            // 不关心
        }
    };

    void onEvent(String kind, String detail);
}

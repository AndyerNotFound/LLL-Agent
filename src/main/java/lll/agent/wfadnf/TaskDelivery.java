package lll.agent.wfadnf;

/**
 * 后台线性任务终态的回传通道；任务执行与结果投递是两个独立阶段。
 */
public interface TaskDelivery {

    /**
     * 接收已经保存的最终结果。返回 false 或抛异常时，只重试投递，不重跑任务。
     * 实现方应按 task.uid 保证幂等，避免接收后抛异常造成重复处理。
     *
     * @return true 表示接收方已接受结果（例如进入主代理收件箱），不是用户已读
     */
    boolean deliver(TaskRecord task) throws Exception;

    /**
     * 异步收件箱返回 true：接收方负责先标记 QUEUED，消费后再标记 DELIVERED。
     * 默认同步通道返回 false，由调用方在 deliver 成功后标记 DELIVERED。
     */
    default boolean awaitsConsumption() {
        return false;
    }
}

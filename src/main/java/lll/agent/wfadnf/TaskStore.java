package lll.agent.wfadnf;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.atomic.AtomicLong;

/**
 * 任务记录存储，对应设计图里那三个圆柱体。
 *
 * <p>分两层：本会话的记录，和其他会话的记录（历史任务查询要跨会话翻）。
 * 全是内存实现，进程退出就没了——要持久化就在外面套一层，
 * 接口保持窄，换实现不动核心。
 */
public final class TaskStore {

    private final Map<String, TaskRecord> byUid = new LinkedHashMap<String, TaskRecord>();
    private final Map<String, List<String>> bySession = new LinkedHashMap<String, List<String>>();
    private final AtomicLong counter = new AtomicLong(1);

    public String nextUid(String prefix) {
        return prefix + "-" + Long.toHexString(System.currentTimeMillis()) + "-" + counter.getAndIncrement();
    }

    public TaskRecord create(String uid, TaskRecord.Kind kind, TaskRecord.Mode mode,
                             String sessionId, String parentAgentId, String label) {
        TaskRecord rec = new TaskRecord(uid, kind, mode, sessionId, parentAgentId, label);
        synchronized (this) {
            byUid.put(uid, rec);
            List<String> list = bySession.get(sessionId);
            if (list == null) {
                list = new ArrayList<String>();
                bySession.put(sessionId, list);
            }
            list.add(uid);
        }
        return rec;
    }

    public TaskRecord get(String uid) {
        synchronized (this) {
            return byUid.get(uid);
        }
    }

    public List<TaskRecord> ofSession(String sessionId) {
        List<TaskRecord> out = new ArrayList<TaskRecord>();
        List<String> uids;
        synchronized (this) {
            uids = bySession.get(sessionId);
            if (uids == null) {
                return out;
            }
            uids = new ArrayList<String>(uids);
        }
        for (String uid : uids) {
            TaskRecord r = get(uid);
            if (r != null) {
                out.add(r);
            }
        }
        return out;
    }

    /** 其他会话的任务，给“查询其他会话任务记录存储”用。 */
    public List<TaskRecord> otherSessions(String sessionId) {
        List<TaskRecord> out = new ArrayList<TaskRecord>();
        List<String> sessions;
        synchronized (this) {
            sessions = new ArrayList<String>(bySession.keySet());
        }
        for (String s : sessions) {
            if (!s.equals(sessionId)) {
                out.addAll(ofSession(s));
            }
        }
        return out;
    }

    public List<TaskRecord> unfinished(String sessionId) {
        List<TaskRecord> out = new ArrayList<TaskRecord>();
        for (TaskRecord r : ofSession(sessionId)) {
            if (!r.isDone()) {
                out.add(r);
            }
        }
        return out;
    }

    public int size() {
        synchronized (this) {
            return byUid.size();
        }
    }
}

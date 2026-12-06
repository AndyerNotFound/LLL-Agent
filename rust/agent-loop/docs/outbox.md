# Outbox

The outbox is the single admission point between an approved call and the body that
runs it. It replaces the older counting-semaphore tool budget and gives sub-agent
rounds the same treatment.

```text
model reply -> harness parse -> tool approval -> outbox -> tool body / sub-agent run
```

Approval is always resolved first. A call that waits for a human never holds capacity,
and a denied call never enters a queue.

## Lanes

Two lanes are independent of each other:

| lane | bounded by | counted |
| --- | --- | --- |
| `tool` | `max_tool_parallelism`, plus optional `tool_parallel_limits[name]` | tool bodies |
| `subagent` | `max_subagent_parallelism` | dispatched sub-agent rounds |

`tool_parallel_limits` is a `BTreeMap<String, usize>` on `AgentConfig`. A tool that is
absent from the map is bounded only by the lane; a value of `0` means the same. A
per-tool cap rejects only that tool name: a waiter held by its own cap is skipped and
the next tool in line may start, so one busy name cannot close the lane.

## Queue order

Waiters are granted by `(priority, ticket)`:

1. higher `OutboxPriority` first (`high`, `normal`, `low`);
2. otherwise first-in-first-out, by the ticket assigned when the call enters the lane.

Granting skips a waiter that cannot fit, so a per-tool cap never blocks a different
tool behind it. Capacity is reserved before the waiter wakes, so a grant cannot be lost
between the scheduler and the parked thread.

An idle lane admits immediately: no queue entry, no ticket wait.

## Bypass

`Tool::outbox_policy` defaults to `OutboxPolicy::Queue`. `OutboxPolicy::Bypass` runs the
call without a permit and without waiting:

- privileged commands (`kill`, `exit`, `clear`) and any host tool registered with the
  same policy;
- coordination tools that wait on another agent: `dispatch_sub_agent`,
  `control_sub_agent`, `wait_task`.

The second group matters for correctness, not just latency: a parent that holds the only
permit while waiting for a child can deadlock the child that needs that permit. Bypassed
calls are counted in `stats.bypassed` and never consume lane capacity.

Host control-plane operations are not tool calls and do not queue either. A
`send_message` or `reroll` that arrives at a saturated sub-agent lane is refused with
`sub-agent limit N reached` instead of blocking the control response; fresh dispatches
queue instead.

## Sub-agents

A dispatch returns its stable uid immediately. The round itself is a background task:

- the task record is created as `queued` and stays `queued` until the outbox admits it;
- the worker takes the `subagent` permit for the whole round and releases it when the
  run ends, fails, or is cancelled;
- if the lane is saturated the round waits; dispatch does not fail.

A dispatch issued from inside an admitted sub-agent inherits that run's permit instead of
queueing for a second one. Queueing there would deadlock a parent that waits for the
child it just dispatched. Nesting is still bounded by `max_agent_depth`.

## Execution pool

Admission and execution are separate. The outbox decides who may run; the runtime's
bounded tool pool runs the bodies. A caller that submits more calls than the lane can
start hands the overflow to that pool, so the pool may hold a single agent's own backlog
before those calls reach the lane. Cross-agent admission, per-tool caps and sub-agent
rounds are always decided by the outbox, and a call never runs above a limit.

## Deadlines and cancellation

Every wait is bounded by the caller's `CancellationToken`:

- deadline expiry removes the queue entry and returns `OutboxError::TimedOut`;
- an abort returns `OutboxError::Cancelled`;
- a granted ticket is always honoured, even when cancellation lands at the same moment,
  so a permit is never leaked.

Nested calls on a thread that already holds the lane reuse the outer permit, mirroring
the inline nested tool batches.

## Observability

`AgentRuntime::outbox_snapshot()` (and the daemon `status` reply, under `outbox`) reports
per-lane limits, running counts, queued counts, the queue in grant order, and counters:
`admitted`, `queued`, `bypassed`, `completed`, `cancelled`, `timed_out`, `peak_queue`,
`longest_wait_millis`.

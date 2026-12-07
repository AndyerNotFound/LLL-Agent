# Stateful sub-agent runtime

The public tools are `dispatch_sub_agent`, `inspect`, and `control_sub_agent`.
`inspect` reads a stable `uid` and a generic `task_uid` through one shape, so the old
`query_sub_agent` / `wait_task` / `query_task` split is gone. The old dispatch
arguments `prompt` and `foreground` are rejected.

## Identity and results

A stable `uid` identifies a conversation. Every execution of that conversation
has a separate `task_uid` and an immutable terminal TaskRecord. A background
request (the default) returns immediately. A foreground request returns a
snapshot after completion, failure, cancellation, or an approval boundary that
requires the waiting caller to act. It does not hold the caller hostage while
waiting for that caller's own approval.

Foreground completion is returned inline without a duplicate terminal inbox
message. Yielding at an approval boundary enables ordinary terminal delivery for
the rest of that execution. Every continuation triggered by a message is a
background execution. Completion notices name both the stable `uid` and the
internal `task_uid`; inbox deduplication is per internal task, not per stable UID.

## Delivery

Only `Completed` is a returnable answer. A failed or canceled round stays readable
through its task record and the snapshot's `error`, but it never enters the
parent's inbox: a parent must not be handed a failure as if it were a result.

An unread completion message is addressed by the *latest* completed round. When the
same conversation completes another round before the parent collects the first
message, the newer result replaces the pending message in place; the replaced round
is not merged into it. A message the parent already drained is never rewritten, so
delivery stays exactly once per collected result.

Every round keeps its own immutable `TaskRecord`, and `SubAgentSnapshot.task_uids`
lists them in order. `inspect` with `task_uid` reads one round even after a
newer round replaced its inbox message, and with `wait_ms` it blocks on either a stable
`uid` (current round) or a single `task_uid` (background task or one round). Neither
read consumes the inbox message. A round that is still `In pending` has no
returnable output: resuming a conversation clears the snapshot output until that
round finishes.

The external status vocabulary is exactly:

- `In pending`: admitted, queued in the outbox, running, or awaiting tool approval;
- `Completed`: the latest execution finished normally;
- `Failure`: model error, step limit, deadline, approval timeout, or admission error;
- `Canceled`: explicitly canceled, or stopped by inherited cancellation.

Queries do not consume snapshots, results, or approval requests.

## Presets, routes, and permissions

Children inherit their parent's system prompt with an appended delegation
instruction, effective AgentConfig, session, network/model adapter, and tool
implementations. Provider credentials and host network identities stay in the
shared runtime, not in model-visible presets.

An omitted `allowed_tools` inherits the parent's tool set. Host roots retain the
live registered tool set, including tools registered after constructing a root.
Existing delegated conversations keep their captured capabilities; a newly
registered root tool is available only to later delegations, not retroactively
granted to existing children. Register tools before the first run when using the
optimizer's frozen schema prefix. An explicit list, including an empty list, only
narrows the captured set. Unknown tools and attempts to restore a
tool absent from the parent are rejected. The same policy is checked when tools
execute; hiding a schema alone is not authorization.

Model selection is disabled by default. A host can enable
`AgentConfig::subagent_model_selection`, but overrides must still appear in
`ModelClient::available_routes()`. ProviderRouter returns only configured route
names. An explicit single-endpoint adapter has no selectable routes by default.

Direct-child ownership is `(session_id, parent_uid)`. Queries, messages, cancel,
and reroll do not grant access to siblings or other sessions. Cancellation of an
owned child also stops its descendant conversations and their detached task
workers. A terminal child is skipped by normal cancel; its old result is not
rewritten.

## Approval

With `subagent_tool_approval` enabled, only tools whose `requires_approval()` is
true request approval. The optional `approver` is `parent`, `user`, or a UID on
the child's ancestor chain. A sibling or unrelated agent cannot be appointed.
The actor assigned to a request is checked again when the decision arrives.
An assigned ancestor may approve a descendant request without gaining general
query/control rights over that descendant.

`control_subagents_as_user` is a trusted host API, not a model tool argument.
Models cannot set an actor flag in ControlRequest. The CLI's private IPC endpoint
uses that host API only for decisions assigned to `user`. Agent-assigned requests
must be answered by the designated agent's actual loop.

The managed approval policy replaces the host ApprovalHandler for those child
tools. Disable `subagent_tool_approval` to retain the host policy. Approval waits
inherit cancellation/deadlines and use a finite five-minute fallback if the host
disables the overall sub-agent timeout. Expired approvals produce `Failure`.
An ancestor that cannot be resumed because admission is unavailable does not
silently auto-approve: the request is canceled and the tool is denied.

Interrupt messages invalidate unanswered approvals from the interrupted child.
Inbox messages do not bypass an existing approval. A detached child tool's
approval is resolved before dispatch, while its owning conversation can still
receive and answer it.

## Messages, reroll, and cancellation boundaries

`send_message` defaults to `delivery: inbox`. It does not cancel an active model
attempt. `interrupt` cancels the uncommitted attempt through the existing feedback
lane, withdraws stale model/tool drafts at commit, and inserts the new message at
the next safe boundary. Neither delivery mode reverses tools that already ran.

A `Completed` conversation can receive another message and resume its saved
transcript under the same stable UID, with a fresh task record. A rejected idle
continuation removes the newly queued message so a retry does not duplicate it.
Failed/canceled conversations require reroll rather than implicit resurrection.

Reroll requires a single UID and rejects `Completed`; send a message to continue
such a conversation. It cancels the source subtree, waits up to five seconds for
registered worker bodies to exit, and creates a new stable UID from the committed
checkpoint. It preserves source records and links `reroll_of`. Committed tool
calls are not replayed. If a worker is still stopping, reroll fails explicitly
instead of overlapping a new run with its live side effects.

Tool cancellation is cooperative. Managed child tools execute inline on bounded
child worker threads so pending approvals cannot exhaust the parent's tool pool.
A custom tool that ignores its token can keep its worker and outbox permit until
it really returns. No thread-kill or rollback guarantee is provided. Side effects
that a custom tool itself detaches beyond its return are outside the runtime's
worker-lifetime guarantee.

## Lifetime and resource limits

This supervisor is in memory only. Restarting the process loses conversations,
mail, and task records; it does not reconstruct or replay work. The daemon is an
explicit foreground host for the same runtime, not durable storage.

The existing background-task, sub-agent concurrency, depth, step, and timeout
limits still apply. Child conversation workers use dedicated threads bounded by
sub-agent admission rather than occupying the generic background worker pool.
Each address accepts at most 128 queued child messages, a conversation retains up
to 128 approval events (old answered events are evicted first), and a runtime
admits at most 4096 stable sub-agent conversation records cumulatively. These are
explicit rejection bounds, not a claim of constant memory usage: transcripts and
per-run task history remain session-local history until process shutdown. Hosts
with durable/indefinitely long sessions must supply a separately designed archive
or restart policy; no terminal UID is silently reused or reclaimed here.

`max_tool_parallelism` is one budget for the whole runtime, not one per agent: the
root loop, every managed child, and every background tool body draw from the same
outbox lane, so raising `max_subagent_parallelism` does not multiply tool
concurrency. `max_subagent_parallelism` is a separate lane held for the whole
round, so a dispatch beyond it waits instead of failing.

`dispatch_sub_agent`, `control_sub_agent`, and a waiting `inspect` bypass the lane through
`Tool::outbox_policy_for`, because a parent that holds a permit while waiting for a
child would deadlock that child at `max_tool_parallelism = 1`. A tool body enters
the outbox after approval and after the foreground/background decision, so an
approval wait never parks capacity; a queued wait honours the call's deadline and
cancellation, and a nested tool batch reuses the permit its thread already holds.
See `docs/outbox.md`.

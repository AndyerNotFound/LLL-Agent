# Foreground sub-agent CLI and local IPC

`lll-agent daemon` is an explicit, foreground-only process. There is no fork,
backgroundization, autostart, persisted conversation, or restart recovery. Clients
connect to an already-running daemon and fail if it is absent. Run one daemon per
socket, in a terminal or under your own process supervisor.

## Start and stop

Use the same endpoint/provider documents as the one-shot CLI:

```sh
lll-agent daemon --config agent.json
# Alternatively, not in addition to --config:
lll-agent daemon --providers providers.yaml

# In another terminal, using the same user and socket selection:
lll-agent daemon status
lll-agent daemon shutdown
```

`--buffered-request` applies only to `--config`, including daemon mode. Provider
mode rejects it. The existing one-shot `--config PATH [PROMPT]`,
`--providers PATH [PROMPT]`, piped stdin, and streaming-output behavior are unchanged.
Daemon startup assembles the root with the existing factory before publishing a
socket. Configuration, credential, network, and model diagnostics are withheld
from generic CLI errors.

Both endpoint modes register `calc`, `echo`, `dispatch_sub_agent`,
`query_sub_agent`, and `control_sub_agent`. They also register `query_task` when
`--mcp-config` is supplied for MCP background tools; otherwise it stays unregistered.
Provider mode permits `--model` only for a host-registered route. Single-endpoint
mode rejects model selection through the runtime. Tool restrictions can only
reduce the parent's registered tools.

## Dispatch, query, and control

```sh
lll-agent subagent dispatch --name researcher --task 'Summarize this assignment'
printf '%s\n' 'A bounded task' | lll-agent subagent dispatch --foreground
lll-agent subagent dispatch --allowed-tools calc,echo --task 'Calculate 2+2'
lll-agent subagent dispatch --allowed-tools '' --task 'Answer without tools'
lll-agent subagent dispatch --approver user --task 'Request user approval if needed'
lll-agent subagent dispatch --approver ancestor main --task 'Use the verified ancestor'
lll-agent subagent dispatch -- --prompt-beginning-with-a-hyphen

lll-agent subagent query
lll-agent subagent query --uid AGENT_UID
lll-agent subagent control --uid AGENT_UID --action send_message --message 'Continue'
lll-agent subagent control --uid AGENT_UID --action send_message --delivery interrupt --message 'Change course'
lll-agent subagent control --uid AGENT_UID --action cancel
lll-agent subagent control --uid AGENT_UID --action reroll
lll-agent subagent control --uid AGENT_UID --action approval --approval-id APPROVAL_ID --decision approve
```

Append `--socket PATH` to server and client commands to select a non-default
socket. Use a short path because Unix socket pathname limits vary by OS. The
server creates only the immediate private parent if missing; higher ancestors
must already exist. Existing directories are checked, never chmod-repaired.

Dispatch is background by default; `--background false` is equivalent to
`--foreground`. Foreground waits for completion or an approval boundary and can
return an `In pending` snapshot. It is not a streaming child-output command.
Tasks are nonempty UTF-8, at most 256 KiB and within the endpoint request limit.
Identifiers are bounded and duplicate flags are rejected. Follow-ups resume the
same stable agent `uid`; a new internal `task_uid` identifies each execution round.
Do not use a task UID for control. Completed children may receive a message but
cannot be rerolled. Reroll is limited to one UID and returns a new agent UID.

Query is read-only and does not consume inbox delivery. All client dispatch,
query, cancel, message, and reroll operations are scoped to session `cli`, parent
`main`. No `--parent`, session, actor, or caller override exists in flags or wire
requests. Omitting a control UID targets the parent's direct children, except
that reroll requires a UID. An explicit approval ID is always required at the
CLI boundary, including batch approval.

### Approval authority and the root supervisor

The default approver is the actual parent agent, **not** the human CLI client.
The runtime verifies explicit ancestor UIDs. `--approver user` assigns approval
to the host user; `daemon status` exposes `pending_user_approvals`, including the
UID, approval ID, tool name, and arguments needed to review the request.

Socket approval calls use `control_subagents_as_user`: only requests assigned
`User` may be approved or denied. A parent-assigned request cannot be approved
by passing `main`, by selecting an ancestor, or by supplying actor data in JSON.
Selecting an approver is not impersonating that approver. Other user controls
remain parent-scoped. A successful batch envelope can contain per-target errors;
the CLI returns nonzero if any target reports an error.

The daemon retains the factory-built `GenericAgent` for `cli/main` on its own
supervisor thread. Every 25 ms while idle, it checks newly queued root feedback,
ordinary terminal messages, and scoped task-status traffic without consuming
those inputs. It calls `resume()` only when new traffic appears. The agent can
then review a child approval and invoke its own `control_sub_agent` tool with
real agent authority. Approval requests do not imply approval: the model can
approve, deny, fail, or reach its limits. The currently registered CLI built-ins
do not themselves require approval; the routing also supports protected tools
when a host extends the factory.

No model/network I/O is performed by socket accept or by a control handler on
behalf of root resumption. Task results use the runtime's native inbox,
which delivers terminal results once per internal task, not once per query or
stable child UID. A foreground IPC result goes to the human, not into the root
transcript as a model-tool result; the daemon publishes its existing terminal
task snapshot through that same deduplicating inbox when needed. It does not
synthesize a second result message. Host takes are drained/discarded separately
and are not logged or fed back as input; the native inbox caps undrained takes
during an active run.
Attempted traffic identities are recorded before resuming. A failed/step-limited
resume with retained feedback does not cause a retry spin: only newly queued
traffic wakes it again. Status reports `root_running`, `root_last_run_failed`,
and `root_runs` without exposing model diagnostics. There is no automatic retry
or manual root-resume command for otherwise unchanged retained work.

## Socket location and filesystem trust

Without `--socket`, selection is:

1. `$XDG_RUNTIME_DIR/lll-agent/agent.sock` when `XDG_RUNTIME_DIR` is set;
2. otherwise the OS temporary directory plus `lll-agent-<effective-uid>/agent.sock`.

An empty, relative, unsafe, or inaccessible XDG directory is an error, not a
reason to silently fall back. XDG's base and the immediate socket parent must
be owned by the effective user and have exactly mode `0700`. A temporary
`create_new`, mode-0600 marker determines the effective UID from its Unix file
metadata, with device/inode/owner-checked exact cleanup. No `/proc`, shell, UID
environment variable, external `id` program, unsafe Rust, or new dependency is
needed. Determining UID requires a writable OS temporary directory even when an
explicit socket is supplied.

The OS temporary-directory alias is canonicalized once (important for macOS).
Explicit socket/XDG paths reject symlink components and `..`; use a canonical
path instead of a symlink such as `/var` or `/tmp` on systems where it is an
alias. Relative explicit socket paths are resolved against the working directory.
Ancestors must be owned by root or the effective user and not group/other
writable, except that a root-owned sticky temporary ancestor is allowed.

The socket is owned by the effective user and chmodded `0600` inside the private
parent before serving clients. Clients verify parent and socket ownership,
type, modes, and identity around connection. Server and client reject symlinks,
unsafe modes, and non-socket endpoints. A same-directory `agent.sock.lock` (or
`<socket-filename>.lock`) must be an owned, single-link, mode-0600 regular file.
`fs2` provides an exclusive, nonblocking lock. The descriptor and identity checks
are retained for the server's lifetime, including bounded shutdown grace.

**Nothing removes an existing socket automatically**, whether it is live, stale,
a regular file, or a symlink. A duplicate server refuses the lock/path. Graceful
shutdown closes the listener and removes only the bound socket with matching
parent and socket device/inode/owner identities. Cleanup consumes its unlink
authority once, so a later destructor cannot retry against an inode-reused
replacement. Replacement files or sockets are never intentionally removed.
The lock file and private directory are left in place; do not delete/replace a
lock file while any server might still own its
inode. After a crash or forced kill, independently confirm no daemon is running
and inspect ownership/type before manually removing only the stale socket.
There is no automatic stale recovery.

### Trust limits

This is filesystem-authorized **same-UID** IPC, not a multi-user network service.
There is no TCP listener, cross-user authentication, capability token, portable
peer-credential check, or isolation from root/another process with the same UID.
POSIX mode checks do not audit extended ACLs. Use a local filesystem with normal
Unix socket/lock/permission semantics; network filesystems and hostile mount
namespaces are outside the contract. Std pathname metadata checks are not
`openat`/descriptor-relative race-proof traversal; the private parent and trusted
ancestors exclude untrusted different-UID renames under ordinary Unix semantics,
but a same-UID/root attacker can still race names, replace locks, or spoof a
server. Do not use this daemon across an untrusted same-UID boundary.

Tasks, model outputs, approval arguments, and user reasons are deliberate data
in replies to the owning user and may be sensitive. They are not an audit log.
Do not forward these JSON replies to public logs. Snapshot error fields and
runtime top-level failures are replaced with generic diagnostics. Only an
exact allowlist of fixed, redacted manager errors is forwarded for individual
control results; arbitrary provider/custom-tool diagnostics are withheld. The
daemon itself does not log credentials, task text, model output, or operation
errors. A model can still reproduce sensitive data in its ordinary output;
custom code can also log or panic independently of the CLI's error handling.

## Wire protocol and bounds

One UTF-8 JSON object followed by LF is accepted per connection; the server then
writes one JSON envelope and closes. There is no multiplexing, persistence,
streaming, or automatic replay. Extra documents already present in a frame read
are rejected; later bytes are never processed as another operation. Unknown or
duplicate fields, including nested actor/dispatch/control fields, are rejected.
Examples (the trailing LF is required):

```json
{"operation":"dispatch","request":{"task":"Summarize","background":true}}
{"operation":"query","uid":"AGENT_UID"}
{"operation":"control","request":{"uid":"AGENT_UID","action":"send_message","message":"Continue"}}
{"operation":"status"}
{"operation":"shutdown"}
```

Success is `{"ok":true,"result":...}`; failure is
`{"ok":false,"error":"generic diagnostic"}`. Dispatch returns a snapshot,
a UID query returns one object, an unscoped query and controls return arrays,
status returns an object, and shutdown returns
`{"state":"stopping"}` in `result`. Invalid query targets also return failure
envelopes, never raw runtime/provider errors. The CLI prints the response JSON
on stdout; operation failures also produce a generic nonzero-exit diagnostic
on stderr. Connection/framing failures may occur before any JSON is available.

| Resource | Bound |
| --- | --- |
| Request frame, including LF | 1 MiB |
| Response frame, including LF | 4 MiB |
| Task/message validation | 256 KiB (runtime may impose a smaller limit; control reasons have a runtime 4096-byte limit) |
| Concurrent socket workers | 8, with no unbounded queue; excess connections are closed |
| Concurrent dispatch handlers | 4, leaving capacity for other requests under ordinary load |
| Server request-frame read / response write | 2 seconds each, absolute budgets checked across partial I/O |
| Client connection / request write | 2 seconds each |
| Client response read | 15 seconds normally; 330 seconds for foreground dispatch |
| Foreground dispatch wait | 300-second cancellation context, also bounded by the child's inherited runtime timeout |
| Root idle poll / accept idle poll | 25 ms |
| Shutdown worker grace | 2 seconds after closing listener/socket and cancelling root |

The client response timeout accommodates the CLI factory's current 300-second
sub-agent timeout plus IPC margin. Foreground dispatch can return earlier at an
approval boundary. Existing network/tool deadlines also apply. Std has no
portable Unix `connect_timeout`, so one bounded-wait connection attempt runs on
a helper thread; the client process does not wait forever on a full backlog.

Encoding is bounded before writing, including the envelope and LF. An oversized
result produces a small, valid error envelope, not partial/truncated JSON;
query a single UID to reduce a large all-children response. The runtime still
owns task records/conversation history, and snapshot APIs clone their result
before encoding: wire limits are not a total daemon-memory quota. Eight silent
clients can temporarily exhaust socket slots until read deadlines expire;
this same-UID endpoint is not a denial-of-service boundary.

## Shutdown and validation scope

`daemon shutdown` acknowledges the request, stops admission, cancels the exact
root loop token and managed children, closes active client streams, and stops
root supervision. Runtime `cancel_all_subagents()` runs separately from the
accept loop because it serializes with runtime controls. Worker joins occur
only for already-finished threads; unfinished custom work is detached after
the two-second grace and terminates with the foreground process. Built-in CLI
tools/network operations cooperate with cancellation. Rust cannot safely force
an arbitrary in-process custom model/tool to unwind; custom work must honor
cancellation and must not spawn unmanaged external processes. This is not an
external process-tree reaper. No signal handler is installed; forced termination
can leave the socket and requires the explicit manual recovery described above.
Non-Unix platforms return an explicit unsupported error for daemon/client mode.

Test sources are in `src/cli/args/tests.rs`, the owned daemon modules, and
`tests/cli_subagent.rs`. They cover parser compatibility, real same-UID Unix IPC,
provider/endpoint tool visibility, UID continuity, root terminal delivery,
protected-tool approval authority and root resumption, retained-feedback retry
suppression, unsafe/symlink/duplicate/stale endpoints, lock safety, exact cleanup,
invalid/bounded frames, response overflow/redaction, no autostart, and shutdown
cleanup. Integration fixtures use local HTTP only and kill/wait subprocesses on
failure. Run the full Rust check, tests, Clippy, and formatting gates in CI;
local compilation remains a host-authorization decision. No additional dependency
or application-version change is required by this module.

# Host bridge protocol (v1)

The bridge runs the agent loop in a child process and leaves the platform in the
parent. It exists so an application that already owns credentials, HTTP,
streaming, quota, attachments and device tools does not have to reimplement the
loop, the approval order, the workspace jail, the sub-agent hierarchy or the
compaction policy — and so the loop does not have to reimplement the platform.

```
host                                   bridge (lll-agent bridge)
 |  open  --------------------------->  build runtime
 |  <--------------------------  ready
 |  run   --------------------------->  loop
 |  <-------------------  model_request  |
 |  model_delta* / model_reply  ------>  |
 |  <--------------------  tool_request  |
 |  tool_reply  ---------------------->  |
 |  <----------------  approval_request  |
 |  approval_reply  ------------------>  |
 |  <-------------------------  turn_end
```

## Framing

One JSON document per line, UTF-8, `\n` terminated. A frame that arrives without
its newline is refused: a truncated document is never repaired. The limit is
16 MiB including the newline, in both directions.

## What crosses, and what does not

| Stays in the host | Crosses |
|---|---|
| API keys, OAuth tokens, refresh logic | nothing credential-shaped |
| HTTP client, retries, proxy policy | one finished reply and its usage |
| Attachments, OCR, image bytes | only what a tool returns |
| Device permissions, UI automation | one tool result |
| Provider quirks and codecs | a normalised assistant message |

## Host → bridge

### `open`

Must be the first frame. Builds one agent; a fresh process per conversation is
expected.

```json
{
  "type": "open",
  "protocol": 1,
  "session_id": "s1",
  "agent_id": "a1",
  "conversation": "optional task-list slot, defaults to agent_id",
  "system_prompt": "assembled by the host",
  "workspace": {
    "root": "/abs/path/the/model/may/touch",
    "mask_paths": true,
    "mask": "root",
    "strict": false,
    "max_read_bytes": 1048576,
    "max_output_bytes": 200000,
    "max_command_millis": 120000,
    "max_map_files": 400
  },
  "tools": [
    {
      "name": "ask_user",
      "description": "…",
      "parameters": {"type": "object", "properties": {}},
      "requires_approval": false,
      "read_only": true
    }
  ],
  "limits": {
    "max_steps": 256,
    "max_tool_parallelism": 4,
    "respect_read_only": true
  }
}
```

* `workspace` absent ⇒ no workspace tools are registered.
* `tools` are declared to the model exactly as given and executed by the host.
* A host tool may not take the name of a built-in workspace tool; the session is
  refused instead of silently shadowing one.
* `read_only` is a scheduling declaration, not a permission. With
  `limits.respect_read_only` set, each run of adjacent read-only calls is
  submitted together and every other call fences the batch: it starts alone,
  after everything before it finished. Without the flag — the default, so an
  older host keeps its behaviour — the whole batch is submitted at once.
  A tool that omits `read_only` is treated as a write.

### `run`

```json
{"type": "run", "input": "the user's message"}
```

An empty `input` resumes queued work without adding a message.

### `abort` / `shutdown`

`abort` cancels the live turn; the bridge still answers with `turn_end`.
`shutdown` cancels and stops the process after the current turn.

## Bridge → host

### `ready`

```json
{
  "type": "ready",
  "protocol": 1,
  "session_id": "s1",
  "agent_id": "a1",
  "tools": ["ask_user", "dispatch_sub_agent", "update_task_list"],
  "workspace_tools": ["read_file", "write_file"]
}
```

Compare `tools` with what was sent: a name the bridge refused must be visible
before the first turn, not discovered when the model calls it.

### `model_request`

```json
{"type": "model_request", "id": "model-1", "messages": [...], "tools": [...], "model": "route", "stream": true}
```

Answer with `model_delta` frames (any number, each `{"type":"model_delta","id":"model-1","text":"…"}`)
and exactly one terminal answer:

```json
{"type": "model_reply", "id": "model-1", "message": {"role": "assistant", "content": "…"},
 "usage": {"prompt_tokens": 12, "completion_tokens": 34}, "model": "gpt-5"}

{"type": "model_reply", "id": "model-1", "error": {"kind": "transient", "detail": "connection reset"}}
```

`error.kind` is one of `transient`, `rate_limit`, `fatal`, `context_overflow`. The
bridge owns the retry budget: report the failure, do not retry it in the host.
`context_overflow` makes the loop compact and retry once.

### `tool_request`

```json
{"type": "tool_request", "id": "tool-ask_user-1", "call_id": "call-1", "name": "ask_user", "arguments": {}, "timeout_millis": 600000}
```

```json
{"type": "tool_reply", "id": "tool-ask_user-1", "content": "{\"answer\":\"yes\"}", "error": false}
```

### `approval_request`

```json
{"type": "approval_request", "id": "approval-1", "call_id": null, "tool_name": "phone_use", "arguments": {}, "depth": 0}
```

```json
{"type": "approval_reply", "id": "approval-1", "approved": false, "reason": "not now"}
```

An unreachable host **denies**. Approval is never granted because a transport was
slow.

### `turn_end`

```json
{"type": "turn_end", "turn_id": 1, "status": "completed", "output": "…", "error": null, "steps": 3, "usage": {}}
```

`status` is `completed`, `max_steps`, `aborted` or `error`.

### `error`

```json
{"type": "error", "kind": "protocol", "detail": "…", "fatal": true}
```

`fatal: true` means the bridge is closing; `fatal: false` means the frame was
ignored and the session continues.

## Rules a host must follow

1. **Answer every request exactly once.** The bridge blocks on the answer; a
   missing one ends as a timeout, which becomes a tool error or a model failure.
2. **Correlate by `id`, not by order.** Read-only tool calls run concurrently and
   may be answered in any order.
3. **Never send a credential.** There is no field for one, by design.
4. **Keep tool names stable.** They are the model's contract, the approval key
   and the UI's key.
5. **One process per conversation.** State is per session; two conversations in
   one process would share a task list slot.

## Why the model call is reversed

Handing the loop a long-lived secret would duplicate the host's token refresh,
proxy policy, quota accounting and price table inside a second process, and put
a refresh token there. Asking for a completion instead keeps every credential
where it already is.

## Why tool calls are reversed

`phone_use`, `ask_user`, clipboard and TTS cannot move into a Rust process, and
tools whose result UI already exists must keep their exact result shape. A host
tool is a real `Tool` in this crate: approval order, parallel scheduling,
cancellation and error rendering are unchanged.

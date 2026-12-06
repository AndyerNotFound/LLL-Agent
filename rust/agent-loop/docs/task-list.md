# Task lists

A task list is the model's explicit plan for one conversation. It is not a second
transcript and it is not a background scheduler. The list survives across turns and
process restarts, but every decision about a task still happens inside the normal agent
loop.

## States

| State | Meaning |
| --- | --- |
| `waiting` | Planned but not started. |
| `in_progress` | The model is working on it. |
| `completed` | Done, whether manually or by a criterion. |
| `cancelled` | Deliberately abandoned. |

A user can change any task to any state from the CLI. A model changes the list with the
`update_task_list` tool. Both paths increment a revision; a model call that was built
against an older revision fails with the current list instead of overwriting the user's
change.

## The tool

`update_task_list` replaces the whole list atomically:

```json
{
  "revision": 3,
  "tasks": [
    {
      "id": "report",
      "content": "Write the report",
      "status": "in_progress",
      "completion": {"mode": "manual"}
    },
    {
      "id": "tests",
      "content": "Run the test suite",
      "status": "in_progress",
      "completion": {
        "mode": "auto",
        "criterion": {
          "all": [
            {
              "tool": "run_shell",
              "status": "ok",
              "output_contains": "test result: ok",
              "min_count": 1
            }
          ]
        }
      }
    }
  ],
  "remind_every": 3
}
```

* `revision` is the revision the model last saw. Use `0` for a new list.
* `tasks` is the complete replacement. Tasks omitted from the array are removed.
* `remind_every` is optional. Omit it to keep the current value. `0` disables repeated
  reminders; the default is 3 model steps.
* At most 128 tasks, 64 bytes per id, 2000 bytes per content, and 16 conditions per
  criterion. Task ids use ASCII letters, digits, `.`, `_` and `-`.

The tool result is the new list with its revision. A revision conflict returns the
current list and its revision; the model must re-read and retry.

## Manual completion

Set `status` to `completed` (or `cancelled`) and leave `completion.mode` as `manual`.
This is the only required path for tasks that have no machine-checkable completion
condition.

## Automatic completion

Automatic completion is deterministic. The model supplies a criterion when it creates
the task; the module evaluates that criterion against tool results without another model
call.

A criterion contains exactly one of `all` or `any`. Each condition has:

| Field | Meaning |
| --- | --- |
| `tool` | Exact tool name, or `*` for any tool. |
| `status` | `ok`, `error`, or `any` (default `ok`). |
| `output_contains` | Case-sensitive substring of the raw tool result body. |
| `min_count` | Number of matching results required (default 1, max 1000). |

An `all` group is satisfied when every condition reaches its `min_count`. An `any` group
is satisfied when at least one condition does. A task completes when its status is
`in_progress` and its criterion is satisfied.

Rules that matter in practice:

* Only tool results produced **after** the task entered `in_progress` or its criterion
  changed are counted. A result from before the task existed cannot complete it.
* A task that is `waiting`, `completed` or `cancelled` is not evaluated.
* The `update_task_list` tool's own result never matches a criterion.
* Skipped calls (cancelled before execution) are not observed.
* A manual status change always wins. Moving a task back to `in_progress` re-arms its
  criterion from the current observation sequence.
* A criterion is a verifier, not a model judgement. If no tool result matches, the task
  stays in progress even if the model's text says it is finished.

When a criterion completes one or more tasks, the loop publishes one low-priority
`[task list] auto-completed by criterion` notice. It is delivered after the tool results
that caused it.

## Reminders

The list is not re-sent on every tool call and a list update does not itself trigger a
reminder. A reminder is generated at a model-step boundary when the configured interval
has elapsed:

```text
[task list reminder] revision=7; only in-progress tasks are shown.
- [tests] Run the test suite (auto)
```

* Only `in_progress` tasks are repeated.
* The default is every 3 model steps. `remind_every` can be changed by the tool or by
  `lll-agent task remind N`; `0` or `off` disables repeats.
* A list update or user status change resets the interval, so a reminder cannot arrive
  immediately after an update.
* When there is no `in_progress` task, no reminder is generated. Completed, cancelled and
  waiting-only lists are silent.
* Reminders are lower priority than tool results. They are appended after the tool
  exchange and older history, and the context builder drops them first when the next
  request would not fit.

## Persistence and conversations

The list is keyed by an opaque conversation slot:

* the daemon root uses `cli/main`;
* a one-shot run creates a fresh `run-<random>` slot unless `--conversation ID` names an
  existing one;
* a sub-agent uses its stable agent UID, so a sub-agent reroll (which allocates a new UID)
  naturally gets an empty list;
* `lll-agent conversation reroll` advances the root's generation. The new generation
  starts empty, while the old generation's JSON file remains on disk.

State lives under `--state-dir`, `$LLL_AGENT_STATE_DIR`, `$XDG_STATE_HOME/lll-agent`, or
`~/.local/state/lll-agent`. The store creates a private `task-lists/` directory (mode
0700 on Unix) lazily on the first write; index and list files are mode 0600. An unsafe
directory, a symlinked state file, a corrupt list, or a version this binary does not
understand is reported as unavailable rather than silently discarded.

The on-disk files are bounded. The index keeps at most 256 conversation slots; a list
keeps at most 128 tasks. A missing list is an empty revision-0 list, not an error.

## CLI

```sh
lll-agent task list [--conversation ID] [--json]
lll-agent task add --content TEXT [--id ID] [--status STATE]
lll-agent task status ID waiting|in_progress|completed|cancelled
lll-agent task remove ID
lll-agent task remind N|off
lll-agent conversation reroll [--conversation ID]
```

The commands use the daemon over its local socket when one is running; without a daemon
they operate on the same store directly. `--local` forces the local path, and `--socket
PATH` selects a non-default daemon. Without `--conversation`, local commands use the most
recently touched task list; the daemon defaults to its root conversation.

`task add` always creates a manual task. Automatic criteria are authored by the model
through the tool; a user can still complete, cancel, restart or remove such a task from
the CLI.

## Failure behavior

* A stale revision never overwrites a user change.
* A failed disk write leaves the in-memory list unchanged and returns a generic state
  error; the tool does not leak paths or file contents.
* A reminder whose revision or generation is out of date is discarded before the next
  request. An automatic-completion notice is kept as an event for its generation.
* A corrupt or unreadable store never silently degrades to an empty list. The CLI and the
  daemon report the failure; the agent continues without task-list reminders.

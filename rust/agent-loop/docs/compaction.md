# Context compaction

Compaction replaces the oldest part of the outgoing request with a summary written by the
upstream model. The local transcript is never edited, so nothing is lost from the agent's
own record; only what the next request carries changes.

```text
model reply (usage over threshold, with tool calls)
  -> reserve a place in the compaction lane
  -> finish the tool batch the reply asked for
  -> claim the reservation, ask the model for a summary
  -> install the summary as the outgoing prefix, continue the run
```

## Thresholds

Thresholds live in the provider document, so the models that decide them are the models
that own them:

```json
{
  "compaction": {
    "threshold_tokens": 96000,
    "retain": {"mode": "messages", "count": 8},
    "models": {
      "gpt-4o-mini": {"threshold_tokens": 96000},
      "claude-sonnet-4": {"threshold_tokens": 150000, "retain": {"mode": "tokens", "count": 24000}}
    }
  }
}
```

Resolution order for one completion: the upstream model that answered, then the route
name, then the document defaults. A `threshold_tokens` of `0` disables compaction for
that entry without affecting any other. A document with no threshold anywhere leaves
automatic compaction off, which is what a single-endpoint `--config` setup has always
done; `--config` accepts the same `compaction` block.

A single-endpoint configuration can also set it directly:

```json
{
  "compaction": {
    "threshold_tokens": 96000,
    "retain": {"mode": "tokens", "count": 24000}
  }
}
```

The threshold is compared against the `prompt_tokens` the provider reported for that
reply, not against a local estimate. A reply only triggers compaction when it also
carries tool calls: a reply without tool calls ends the run, so there is nothing to
continue and no reason to spend a request summarizing.

## Retention

| rule | keeps |
| --- | --- |
| `{"mode": "messages", "count": N}` | the newest `N` messages |
| `{"mode": "tokens", "count": N}` | the newest messages whose total estimate is closest to `N` tokens |

A token rule cuts at the boundary with the smallest absolute distance to the target, so
it may keep slightly more than asked rather than less. Neither rule ever splits an
assistant `tool_calls` message from the tool results that answer it: the cut moves
outward until the pair is whole. The system prompt and optimizer memory are never
summarized; memory is state rather than history, so it is carried into the new prefix.

## What a request carries

```text
system prompt + installed prefix + transcript[tail_start..] + queued messages
```

`AgentLoop::messages()` always returns the complete transcript.
`AgentLoop::prefix_messages()` returns the installed summary, and
`AgentLoop::retained_start()` is the transcript index where the outgoing view resumes.
`RunResult::compactions` and `AgentLoop::compaction()` report what each pass did.

Replacing the system prompt drops the installed prefix, because the prefix is indexed
against the transcript it was built from.

## Failure

A failed summarization never ends the run. The transcript is intact, so the next step
simply carries it again, and `RunResult::compactions` stays empty. Provider diagnostics
are reduced to a kind: the run result never carries upstream text.

## Concurrency

Compaction runs in its own outbox lane with a default capacity of one
(`max_compaction_parallelism`). It never consumes a tool permit, and a second request
waits instead of summarizing the same transcript twice. See `outbox.md` for the
reservation that puts the work behind the tool batch it was decided in.

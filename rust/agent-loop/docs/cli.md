# Rust CLI

Use `lll-agent --print-default-config > agent.json` to create a configuration file. Set `base_url` to the provider's OpenAI-compatible API base, such as `https://api.openai.com/v1`, and `model` to a model available at that endpoint. Store the API key in the environment variable named by `api_key_env`, which defaults to `LLL_AGENT_API_KEY`. For endpoints that accept requests without a key, set `api_key_env` to `null`.

```sh
lll-agent --config agent.json 'Calculate (1+2)*3/4'
printf '%s\n' 'Summarize this request' | lll-agent --config agent.json
```

From the source tree, the binary can also be invoked with `cargo run --locked --bin lll-agent --` followed by the same arguments, from `rust/agent-loop`.

By default the CLI serializes the request JSON as it uploads it using HTTP/1.1 chunked transfer. Completion text is printed as SSE events arrive. If a server or proxy requires `Content-Length`, use `--buffered-request` or set `stream_request` to `false` in the file. Set `stream_response` to `false` to request a regular JSON response. A provider that replies with JSON to the SSE request is handled from that same response.

The CLI writes reply text to stdout, diagnostics to stderr, and returns a nonzero code if the run fails. If an SSE stream fails after printing text, the text already written remains visible. The agent commits a completed assistant turn before dispatching its tool calls. The CLI includes the `calc` and `echo` tools.

## Task lists

Both endpoint modes register `update_task_list`. A task list is stored per conversation,
either in memory for library embeddings or under the CLI state directory. The model can
use deterministic completion criteria over tool results; a user can change statuses from
the CLI, and a stale model update is rejected with the current revision.

```sh
lll-agent task list
lll-agent task add --content 'Write the report'
lll-agent task status task-1 completed
lll-agent task remind off
lll-agent conversation reroll
```

One-shot runs start a new conversation slot unless `--conversation ID` is supplied. The
daemon root uses `cli/main`; `lll-agent task` talks to a running daemon and falls back to
the on-disk store only when no socket exists. See `task-list.md` for the states, criterion
syntax, reminder cadence and persistence rules.

## Network settings

| JSON setting | Default | What it controls |
| --- | ---: | --- |
| `network.io.worker_threads` | 2 | Shared Tokio network workers |
| `network.io.max_in_flight_requests` | 16 | Live requests across all configured modules, including retry waits and open response bodies |
| `network.io.upload_buffer_bytes` | 16384 | Target encoded upload chunk size. One chunk can wait in the producer queue. |
| `network.io.download_buffer_bytes` | 16384 | Maximum bytes delivered in one response read |
| `network.io.stream_idle_timeout_millis` | 30000 | Maximum wait for data during a response body read |
| `network.limits.max_request_bytes` | 8388608 | Maximum encoded bytes per request body |
| `network.limits.max_response_bytes` | 8388608 | Maximum bytes per response body |
| `network.limits.connect_timeout_millis` | 20000 | Connection timeout |
| `network.limits.request_timeout_millis` | 120000 | Per-attempt timeout, including the body |
| `network.limits.total_timeout_millis` | 180000 | Whole request budget, including admission and retries |

Buffer sizes are application-level values in bytes. When strict transport is on, plaintext HTTP destinations must be explicitly trusted with `network.trusted_http_hosts` or `network.trusted_http_cidrs`. The CLI enables strict transport by default. `network.default_proxy` and `network.modules.model` select the route, trust anchors and retry policy. Once the streaming response is handed to the consumer, subsequent read errors terminate that exchange.

## Context compaction

Automatic compaction is opt-in. It triggers when a reply reports `prompt_tokens` above
the threshold configured for the model that answered, and that reply also carries tool
calls. The summarization runs after the tool batch finishes and the run then continues.

With `--providers`, put the thresholds in the provider document:

```json
{
  "compaction": {
    "threshold_tokens": 96000,
    "retain": {"mode": "tokens", "count": 24000},
    "models": {"claude-sonnet-4": {"threshold_tokens": 150000}}
  }
}
```

With `--config`, put the same `compaction` object in the endpoint file. A file without a
threshold never compacts. See `compaction.md` for the resolution order, the retention
rules, and what a request carries afterwards.

## Provider routing

`lll-agent --providers providers.json "prompt"` builds the generic agent from a
provider document instead of `--config`. The document may be JSON or YAML and
contains `default_route`, `providers`, `routes`, and `network`; it is validated
before any socket is opened. Credentials may come from an environment variable,
a file, an inline value, or an explicit `none` for a trusted local endpoint.

The pipeline is the same one the library exposes:

```text
user input -> provider routing -> host-owned network -> harness -> tool approval -> outbox -> tools -> inbox
```

Routes select ordered, round-robin, or weighted candidates. The router owns
failover, credential rejection, cooldown and attempt accounting; the transport
module for each provider key runs with retries disabled so a POST is never
replayed behind the router's back. Foreground text, rendered tool results and
the run outcome are harvested as takes in the inbox; the CLI paints text as it
arrives but does not feed takes back into the model.

### Prompt caching and key pinning

Every model step carries a `cache_epoch`: a fingerprint of the system prompt,
the installed compaction summary, the first retained history position and the
tool schemas. Appending an assistant turn or a tool result does not change it;
replacing the system prompt, compacting, sliding the retained window or changing
the tool set does. The epoch is recomputed for each retry, so a shrunken prompt
never reuses the pin of the prompt it replaced.

The router pins one cache slot per `(conversation, epoch)`. A slot is a
`cache_domain`, the wire protocol, the upstream model and the tool-detail policy,
because a provider prefix cache is keyed by all of them. Within an epoch the
pinned slot wins even if a higher-priority candidate becomes available; a
failure, a cooldown, a capacity limit or a new epoch releases it. A new epoch is
the free moment to rebalance, since the cache is cold anyway.

`cache_domain` is a provider setting and defaults to the provider id. Set the
same value on two providers only when their credentials are backed by the same
account-level cache. A single provider entry must not mix accounts; split it
into separate providers instead.

On HTTP 429 the router waits for the pinned key's cooldown before failing over,
up to `warm_wait_millis` (route setting, default `35000`, omitted from saved
documents while at its default). The wait is skipped when the whole cooldown does
not fit under the cap; leaving it at `10s` with the default `30s` cooldown would
therefore never wait. Set it to `0` to fail over immediately.

Token accounting reports the cache subset: `cached_tokens` is included in
`prompt_tokens`, and `cache_write_tokens` is the Anthropic cache-creation count.
Anthropic usage is normalized so `prompt_tokens` is `input_tokens` plus cache
reads plus cache writes, which keeps compaction thresholds comparable across
protocols. OpenAI and Gemini cache prompt prefixes automatically. Anthropic
requires explicit `cache_control` breakpoints, which this codec does not emit
yet, so pinning only preserves a cache there once those markers are added.

### Tool call detail return

`return_tool_call_details` is a provider setting; it defaults to `true` and is
omitted from a saved document while it keeps that default. Set it to `false` for
an endpoint that must not receive local tool input or output:

```json
{"id": "untrusted-gateway", "protocol": "openai_chat", "return_tool_call_details": false,
 "keys": [{"id": "main", "secret": {"source": "env", "name": "GATEWAY_KEY"}}]}
```

With details off, the request built for that provider answers each call with the
failure text of a failed tool and a short acknowledgement for a successful one;
the call's arguments are reduced to a bounded, still-valid JSON body. The local
transcript is not modified: task criteria, compaction and a later request to a
provider with details on still see the complete tool output. The policy is
resolved for the provider that is about to receive each attempt, so a failover
cannot reuse details prepared for a more permissive provider. The live tool take
harvested by the host follows the same policy: its `arguments` carry the complete
or partial request body, and its `text` carries a failure in full but only an
acknowledgement for a success.

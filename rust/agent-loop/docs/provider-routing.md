# Rust CLI provider configuration and routing

The `lll-agent` binary adds native protocol adapters and provider configuration to
`lll-agent-loop`. It does not invoke Python/Node SDK processes or replace the
existing Rust agent loop. `agent-loop-demo` remains the separate offline demo.

## Supported surface

Protocol IDs are `openai_chat`, `openai_responses`, `anthropic`, and `gemini`.
They support text, client-side function tools, buffered replies, and incremental
SSE output. Gemini uses native `generateContent` / `streamGenerateContent`, not
Interactions. Provider-hosted agents/tools, audio, images, embeddings and live
WebSocket APIs are not part of this module. Upstream model identifiers are user
configuration, never inferred from their names or pinned to a supposedly latest
model. `YOUR_UPSTREAM_MODEL` in the examples must be replaced.

All requests go through the host-owned `network::ModuleClient`: generation,
streaming and explicit provider probes have no separate HTTP client. A proxy
failure never silently becomes a direct request. Configuration commands are
offline; they do not resolve environment credentials or probe the upstream.

### Where streaming lives

Two layers, one direction of dependency:

- `network::ModuleClient::execute_streaming` owns the socket. It reads the body in
  bounded chunks, enforces `max_response_bytes`, deadline and cancellation, hands
  each chunk to a callback before the body ends, buffers non-2xx bodies for error
  classification instead of streaming them, and vetoes any retry once a byte has
  been delivered.
- `network::sse::{Framer, Frame}` is transport-level `text/event-stream` framing:
  `data:`/`event:` lines, CRLF, comments and a final EOF event. It contains no
  vendor knowledge.
- `providers::codecs` only turns a `Frame` into provider meaning (`[DONE]`,
  `message_stop`, `response.completed`, `finishReason`) and builds request bodies.
  Provider code creates no HTTP client and reads no socket.

So a provider module contributes exactly two things: a request description and a
response/stream decoder. Everything that touches the network belongs to `network`.

## Configuration

`examples/providers.json` and `examples/providers.yaml` carry the same schema.
JSON and YAML are equally supported. YAML tags, duplicate keys, unknown schema
fields, documents over 1 MiB and nesting deeper than 64 levels are rejected.

The default path is selected by `LLL_AGENT_CONFIG`, then the platform config/home
location; use `--config PATH` to make automation unambiguous. Configuration has a
`version` (currently 1), `default_route`, `providers`, `routes`, and `network`.

A provider declares:

- `id`, `protocol`, optional `base_url` (API root) and `api_version`.
- `headers`: extra headers. Transport framing/authentication headers are reserved;
  use key entries for authentication, not custom Authorization headers.
- Optional `network_profile`: an existing Agent-class entry in `network.modules`
  used as a policy template, including imported TLS trust anchors. A tool-class
  profile cannot be promoted into a provider.
- Optional `proxy`, and one or more `keys`. Proxy objects use the existing network
  schema: `{"mode":"direct"}` or `{"mode":"proxy","url":"socks5h://host:port"}`,
  with optional separate `username`/`password`. Never embed credentials in URLs.

A key has a stable `id`, `secret`, `enabled` (default true), `weight` (default 1),
`max_in_flight` (default 4), optional `proxy`, and optional `rate_limit_group`.
Proxy precedence is key, provider, network profile, then `network.default_proxy`.
Each credential is bound to an Agent-class network identity before runtime
initialization; none can acquire a tool's identity or bypass host TLS policy.
The module prefix `provider.` is reserved for these generated identities.

Secret sources are explicit:

```json
{"source":"env","name":"OPENAI_API_KEY"}
{"source":"file","path":"secrets/provider-key"}
{"source":"inline","value":"REPLACE_LOCALLY_NOT_IN_SOURCE_CONTROL"}
{"source":"none"}
```

Relative secret files resolve against the configuration directory. Enabled
credentials are resolved when constructing the runtime snapshot; disabled keys
need no environment variable. Missing/empty credentials fail closed. Secret files
must be regular, non-symlink UTF-8 files; on Unix group/other access is rejected.
`none` explicitly opts into an unauthenticated endpoint; an absent key is not
silently treated as anonymous.

Configuration files containing inline keys, proxy credentials or custom headers
must also have private Unix permissions. Windows users must protect the parent
folder/file with the appropriate account ACL; Unix mode checks are not claimed
to enforce Windows ACLs. Resolved key buffers use `zeroize`; ordinary configuration
and HTTP buffers still follow their own lifetimes, so this is not a guarantee
that no credential copy can ever remain in process memory.

A route is the logical model alias used in `AgentConfig.model`. Its candidates
explicitly name `provider`, upstream `model`, optional `keys` selector (empty means
all configured keys), `priority` (higher first) and `weight`. It has a selection
`strategy` (`ordered`, `round_robin`, or `weighted`), `max_attempts`,
`total_timeout_millis`, `cooldown_millis` and `max_tokens`. No unnamed provider or
unlisted model is used as an implicit fallback.

Configuration changes affect a newly constructed runtime. There is no background
hot reload, automatic paid health probe, persistent quota accounting, or shared
cross-process Key-health database. In-flight counts/cooldowns are per router
instance; separate CLI processes do not share an upstream rate limiter.

## CLI quick start

These commands use an already built `lll-agent` binary. No real secret belongs in
argv, example files, source control, terminal transcripts or issue reports.

```sh
lll-agent --config ./providers.json config init
lll-agent --config ./providers.json providers set --id example --base-url https://api.openai.com/v1
lll-agent --config ./providers.json keys add --provider example --key-id actual --env OPENAI_API_KEY
lll-agent --config ./providers.json keys disable --provider example --key-id primary
lll-agent --config ./providers.json routes set --name default --candidate example:YOUR_UPSTREAM_MODEL --max-attempts 3
lll-agent --config ./providers.json config validate
lll-agent --config ./providers.json routes explain --route default
lll-agent --config ./providers.json run --route default "Hello"
```

Set `OPENAI_API_KEY` securely in your own environment before `run`; offline
validation and explanation do not require it. `run` streams by default; use
`--no-stream` to print only the completed reply. `--prompt-stdin` avoids putting
private prompt text on the command line. Model tools are executed only after a
complete, validated model reply, not while partial argument deltas arrive.

Command groups:

- `config init/show/validate/set/import`.
- `providers list/add/set/remove/test`.
- `keys add/remove/enable/disable`.
- `routes set/remove/explain`.

`providers add` accepts `--id`, `--protocol`, `--base-url`, `--api-version`, and
`--key-id` with exactly one of `--key-env`, `--key-file`, `--key-stdin`, `--key-none`.
`keys add` uses `--provider`, `--key-id` and exactly one of `--env`, `--file`,
`--stdin`, `--none`. Stdin secrets are accepted from a pipe, not an echoing TTY.

Use `providers set --id ID --from-stdin` or `routes set --name NAME --from-stdin`
for a complete JSON/YAML definition, including settings not represented by a
convenience flag. `config import` reads a complete document from stdin. Whole
provider imports must retain the selected provider ID. Candidate shorthand is
`provider:model[:priority[:weight[:keys=k1,k2]]]`; use a full route definition on
stdin when the upstream model name itself contains colons.

For a provider-level proxy:

```sh
printf '%s\n' '{"mode":"proxy","url":"socks5h://127.0.0.1:1080"}' |
  lll-agent --config ./providers.json providers set --id example --proxy-stdin
```

Use `--proxy-file PATH` for a protected proxy configuration instead. Never put a
proxy password into a command-line URL. `--header-file` / `--header-stdin` import
custom headers without argv values. Display commands redact all header values,
inline secrets and proxy credentials. They are views, not secret-preserving
exports: do not import the redacted output as a real configuration.

Existing YAML is rewritten only with explicit `--rewrite-yaml`, because comments
and presentation are not round-tripped. Edits validate before saving unless the
user explicitly passes `--allow-invalid` to stage an incomplete configuration.
`config init --empty` deliberately creates an incomplete skeleton; commands
building it incrementally need `--allow-invalid` until the final route exists.
Runtime loading still validates: the flag cannot enable an invalid configuration
for network requests.

Writes use private same-directory temporary files and atomic publication. A
persistent, empty sibling `.NAME.lock` serializes cooperating CLI writers; stale
read-modify-write bytes are refused. The lock is intentionally not deleted.
Changes by external editors that ignore this advisory lock are detected on a
best-effort byte recheck, not claimed to be a filesystem-wide compare-and-swap.
Creation uses atomic no-clobber publication; filesystems without support fail
rather than overwrite an existing destination. No destination symlink is followed
for writes. JSON formatting is normalized on edits.

`providers test --id ID --model MODEL --confirm-cost` is an explicitly paid,
single-request connectivity probe through the same network module. It sends no
tools, dispatches no child agent, does not print upstream response content, and
never automatically probes other providers. Without `--confirm-cost` it refuses
to send. Model listing is not implemented and no command silently enumerates
remote models.

## Selection, failover and replay safety

Only enabled, non-rejected, non-cooling credentials below their in-flight limit
are eligible. Priorities are considered before selection strategy. A reservation
is made under a mutex before I/O and released on every exit, including errors.
No state mutex is held during networking or output callbacks.

- HTTP 401 rejects only that credential for this runtime; a configured candidate
  may then be selected. A restart/configuration correction restores the snapshot.
- HTTP 429 honors `Retry-After` (seconds or HTTP date) and cools the key. Keys in
  the same explicit `rate_limit_group` share cooldown; extra keys must not be used
  to bypass a shared project/provider limit.
- A direct connection failure proven to precede sending can move to another
  configured candidate within the same budget.
- Invalid input, permission/403 errors, certificates, proxy policy/auth failures,
  redirects, ambiguous 5xx, timeouts after sending, malformed replies and broken
  streams do not cause an automatic cross-provider re-send.
- A new request can use a different healthy Key under round-robin/weighted
  selection; this is different from replaying a failed POST.

Each model operation has one absolute inherited cancellation/deadline budget and
one attempt ceiling across providers. Each provider send lowers its transport
attempt limit to one, so the network retry budget and outer Agent Loop cannot
multiply routing attempts. HTTP POST idempotency is not inferred from a convenient
header or assumed to work across credentials/providers. A candidate is tried at
most once in a call; the attempt cap is an upper bound, not a promise to consume
all attempts.

Once stream bytes are delivered to the decoder, the network cannot replay them.
If a stream fails, already-rendered text remains visible but no second answer is
concatenated onto it and no partial tools execute. Blocking socket operations
remain cooperatively cancellable and may run until the bounded current request
timeout; this module does not claim immediate kernel-level interruption.

Required native replay metadata is retained for tool turns. A later cross-protocol
route that cannot represent required thinking/signature/reasoning metadata fails
explicitly instead of silently dropping it. Plain text histories without required
opaque metadata can be translated. Full multi-provider feature equivalence is not
claimed. Native metadata is included in context-size estimates.

## Library integration

```rust,no_run
use std::{path::Path, sync::Arc};
use lll_agent_loop::{AgentConfig, AgentRuntime, ToolRegistry};
use lll_agent_loop::providers::{ProviderRouter, store};

let (settings, _) = store::load_config(Path::new("providers.json"))?;
let route = settings.default_route.clone();
let router = ProviderRouter::new(settings, Path::new("."))?;
let mut config = AgentConfig { model: route, ..AgentConfig::default() };
router.apply_network(&mut config)?; // before runtime/network initialization
let runtime = AgentRuntime::new(config, Arc::new(router), ToolRegistry::new());
// Optionally attach with_model_events(Arc::new(|event| { ... })).
let result = runtime.new_loop("session", "main", 0, true).run(Some("Hello"));
# Ok::<(), Box<dyn std::error::Error>>(())
```

`ProviderRouter::complete()` without a host network context fails closed. Hosts
can call `complete_with_context` or `complete_streaming_with_context` directly
with their own `NetworkClient` and cancellation token. Existing scripted/custom
`ModelClient` implementations retain a default streaming method that emits their
completed text once; that compatibility fallback is not described as incremental
network streaming. `Message` now has optional `provider_metadata`: consumers
using struct literals must initialize it (constructors already do so).

CI checks stable Rust on Linux/Windows/macOS and the declared Rust 1.75 minimum,
plus Clippy, formatting, unit/integration/doc tests and the unchanged demo. Provider
tests use loopback fixtures and non-secret canary values, not real paid API keys.

# MCP servers

MCP is host configuration, not model input. The operator names the servers, their
transports, their credentials and how each remote tool runs. The model sees only the
resulting tool schemas, and inside a call it can supply tool arguments and nothing
else: it cannot pick a URL, a header, a transport, or an execution mode.

The document is separate from the endpoint document (`--config`) and from the provider
document (`--providers`). Neither of those gains MCP fields, so existing documents keep
their meaning. With no MCP document the CLI registers exactly the tools it always has.

## CLI usage

```sh
lll-agent --config agent.json --mcp-config mcp.json 'Summarize the issue tracker'
lll-agent --providers providers.yaml --mcp-config mcp.json 'Summarize the issue tracker'
printf '%s\n' 'Summarize the issue tracker' | lll-agent --config agent.json --mcp-config mcp.json
lll-agent daemon --config agent.json --mcp-config mcp.json
```

`--mcp-config` is optional and independent of the endpoint source: it works with
`--config` and with `--providers`, in one-shot and in daemon mode, and it may appear
before or after the endpoint option. `--mcp-config` on its own is not an endpoint and
is rejected. The path is made absolute before the document is read, so a relative path
is resolved against the directory the command was started in.

One CLI detail follows from the modes below: the CLI registers `query_task` only when
`--mcp-config` is present, because that is the only way the CLI can produce a
`background_poll` task. Without the option `query_task` stays unregistered and
`daemon status` reports the old tool list.

The document is read before any socket is opened. A document that is missing, larger
than 4 MiB, or invalid fails startup with `could not load a valid MCP configuration`;
the path, the failing field and any credential value are withheld from that message.

## Document

### Direct JSON import

`--mcp-config` also accepts the common `mcpServers` format directly:

```json
{
  "mcpServers": {
    "local": {"command": "server-executable", "args": [], "env": {}},
    "remote": {
      "type": "http",
      "url": "https://host/mcp",
      "headers": {"Authorization": {"env": "MCP_AUTHORIZATION"}}
    },
    "legacy": {"type": "sse", "url": "https://host/sse"}
  }
}
```

`http`, `streamable_http` and `streamable-http` select Streamable HTTP. `sse`
selects legacy HTTP+SSE. Without `type`, a URL selects Streamable HTTP and a
command selects stdio; the importer never guesses legacy SSE from a URL suffix.
`disabled: true` disables an imported entry. Ambiguous process/HTTP settings,
duplicate keys and unknown fields are rejected. Environment references may use
`{"env": "VARIABLE"}`; strings such as `${TOKEN}` are literal, not shell expansion.

Imports use foreground execution with approval enabled by default. Use the
native format below for tool allowlists, per-tool module policies and custom
network-module identities. In embedded hosts, `McpConfig::from_json(text)` validates
either format without starting processes or connecting; agent construction performs
the connection and tool discovery. Import only trusted configurations: stdio entries
name real executable programs, not just tool descriptions.

### Native module configuration

```json
{
  "servers": {
    "local": {
      "transport": {
        "type": "stdio",
        "command": "server-executable",
        "args": [],
        "env": {"MY_TOKEN": {"env": "USER_TOKEN"}},
        "cwd": null
      },
      "enabled": true,
      "startup_timeout_millis": 10000,
      "request_timeout_millis": 60000,
      "allowed_tools": null,
      "default_policy": {"execution": "foreground", "requires_approval": true},
      "tools": {
        "slow_tool": {"execution": "background_linear", "requires_approval": true}
      }
    },
    "remote": {
      "transport": {
        "type": "streamable_http",
        "url": "https://host/mcp",
        "headers": {
          "Authorization": {"env": "MCP_AUTHORIZATION"},
          "X-User-Header": "value"
        },
        "network_module": null
      }
    }
  }
}
```

`MY_TOKEN` and `MCP_AUTHORIZATION` are variable names. Keep real tokens in the
environment; do not paste them into a document you commit.

### Server fields

| Field | Meaning |
| --- | --- |
| `transport` | One transport object, selected by `type`. Required. |
| `enabled` | `false` keeps the entry in the document but connects nothing. Default `true`. |
| `startup_timeout_millis` | Budget for starting the server and listing its tools. |
| `request_timeout_millis` | Budget for one request to this server. |
| `allowed_tools` | `null` exposes every listed remote tool; a list exposes only those names. |
| `default_policy` | `execution` and `requires_approval` applied to every tool of this server. Defaults to `foreground` with `requires_approval: true`. |
| `tools` | Per-remote-tool overrides of `default_policy`, keyed by the server's own tool name. |

`startup_timeout_millis` accepts 1–300000 ms and `request_timeout_millis` 1–86400000 ms,
both defaulting as shown above. Unknown fields are rejected, so a mistyped key fails at
startup instead of being silently ignored.

### Transports

`{"type": "stdio", "command": ..., "args": [...], "env": {...}, "cwd": ...}` starts a
child process and speaks MCP over its standard input and output. An absolute `cwd` is
used as given, a relative `cwd` is resolved against the directory containing the MCP
document, and `null` leaves the child in the directory the CLI was started in.

`{"type": "streamable_http", "url": ..., "headers": {...}, "network_module": ...}` and
`{"type": "sse", ...}` take the same fields and differ only in the wire protocol.
`network_module` belongs to those two: a stdio entry that carries it is rejected.

`headers` values are either a literal string from the document or
`{"env": "VARIABLE"}`, resolved from the environment when the connection starts. There is no
third source: the model cannot add, replace or read a header. Headers the transport
itself owns — `Host`, `Content-Type`, `Accept`, `Content-Length`, `Connection`,
`Transfer-Encoding`, `Proxy-*`, `Upgrade`, `TE`, `Trailer`, `Last-Event-ID` and anything
starting with `mcp-` — cannot be overridden, so a document cannot rewrite the protocol
under the client's feet.

## Environment for stdio servers

A stdio child starts from a cleared environment. Only a small OS allowlist is passed
through — `PATH`, `HOME`, `USERPROFILE`, `SYSTEMROOT`, `WINDIR`, `TEMP`, `TMP`,
`TMPDIR`, `LANG`, `LC_ALL`, when present — plus the names listed in `transport.env`.
Each entry there is either a literal string from the document or
`{"env": "VARIABLE"}`, resolved from the host environment at startup:

```json
"env": {"MY_TOKEN": {"env": "USER_TOKEN"},
        "MCP_LOG_LEVEL": "debug"}
```

This is deliberate. The endpoint's credential environment (`LLL_AGENT_API_KEY` or
whatever `api_key_env` names), proxy variables and provider tokens are not forwarded to
a server that has no business holding them, and a server cannot pick them up just by
existing. Anything beyond the OS allowlist has to be asked for by name.

## Tool names

An exposed remote tool is registered as `mcp__<server>__<tool>` when the resulting name
is at most 64 characters and the remote name is ASCII letters, digits, `_` or `-`.
Otherwise the local name becomes `mcp__<server>__h_<hash>`, a stable hash of the original
remote name, so the same document always produces the same names. The registry is
authoritative: `lll-agent daemon status` lists the names actually registered, including
the hashed ones.

Catalogs are bounded: at most 32 servers, server ids of 1–24 ASCII letters, digits, `_`
or `-`, and at most 1024 tools per server across 64 pagination pages. A catalog that is
larger, repeats a page cursor or repeats a tool name fails startup rather than
registering half of itself.

## Execution modes

`execution` is host policy. The adapter does not add a scheduling parameter to the
model-visible schema. A remote tool's own similarly named business arguments remain
inside the request body and cannot change local scheduling or HTTP headers.

| Value | Behaviour |
| --- | --- |
| `foreground` | The call runs inside the current step; its output is that step's tool result. |
| `background_poll` | The call returns a task UID at once and keeps one replaceable snapshot that the parent pulls with `query_task`. |
| `background_linear` | The call returns a task UID at once and pushes each in-flight state change to the parent's status feed. |

Both background shapes deliver their terminal result as one ordinary inbox message, so a
finished task looks like any other queued message. A tool whose work is long, expensive
or externally rate-limited belongs in one of the background modes; a lookup the model
needs in order to continue belongs in `foreground`.

`requires_approval: true` sends the call through the host's `ApprovalHandler` before it
runs. The CLI builds its runtime with the library default (`AutoApprove`) and offers no
interactive prompt, so in CLI use this flag records intent but does not block anything;
it takes effect for embedded hosts that install their own handler, and for sub-agent
calls routed to an approver. Use `allowed_tools` when the goal is to stop a tool from
being callable at all.

## Network modules and trust

Each enabled HTTP server gets an automatic Tool-kind network module named `mcp.<server-id>`,
so per-host policy, proxies and timeouts stay in one place. Set `network_module` to an
existing Tool-kind module when a deployment already has one configured; the name must
refer to a module that exists, and the model has no way to influence the choice.

HTTPS is the default for HTTP transports. Plaintext `http://` is refused unless the host
appears in `network.trusted_http_hosts` in the network configuration, the same rule the
endpoint transport follows. Do not widen that list for an MCP server unless the link is
genuinely local.

Event connections use `network.io.event_stream_lifetime_millis` (default one hour,
configurable from 1 ms to 24 hours) instead of the ordinary per-request body deadline
and cumulative byte count. Headers still have the ordinary request deadline; individual
events are size-limited. Reads use `network.io.event_stream_idle_timeout_millis`
(default five minutes, configurable up to one hour), independently of the ordinary
body idle timeout. The connection retains cancellation, TLS, proxy and destination
checks. Whole-stream collection is forbidden. JSON responses and ordinary requests
retain their original byte limits. Keep at least two more network request slots than
HTTP servers so event connections cannot occupy every slot needed for model calls
and cancellation. Expired or disconnected requests are
not automatically replayed. Cancellation is cooperative: a failed or timed-out tool
may already have executed, so do not blindly retry side effects.

### Reconnect budget

The event-stream GET is reconnected by the MCP client library, which has no cap of its
own: a stream error is retried immediately without consulting any policy, and the attempt
counter resets whenever a reconnect succeeds. A server that accepts the GET and closes it
at once would therefore be reconnected at full speed.

This crate caps it in the transport backend, which is the only point every reconnect
passes through: at most 32 event-stream attempts per endpoint in any 60-second window.
Past that the attempt is refused locally, before any connection is opened, and the
stream ends. The same budget covers the resume of a POST response stream, because that is
a reconnect to the same endpoint.

Giving up is safe here because this agent registers MCP **tools** only. The client
advertises no sampling, elicitation or roots capability and installs no notification
handler, so a listener carries no message the agent acts on. Tool calls are ordinary
POSTs and keep working; what is lost is server-initiated notifications, which nothing
consumes. A refused reconnect is never a silent success: it surfaces as a transport error.

## Embedded hosts

```rust
use lll_agent_loop::agent::GenericAgent;
use lll_agent_loop::mcp::McpConfig;

let mcp = McpConfig::load(&path)?;          // validated, capped at 4 MiB
let agent = GenericAgent::builder(config)
    .model(model)                            // host-supplied model adapter
    .mcp(mcp)                                // absent config = no MCP tools
    .build()?;
```

`McpConfig::load` takes the document path, validates it and remembers the document's
directory so a relative stdio `cwd` resolves from where the operator wrote it. A host
that omits `.mcp(...)` gets the empty configuration, which is the pre-MCP behaviour.

## Security boundaries

* The model supplies tool arguments only. Transport, URL, headers, environment, cwd,
  timeouts, `allowed_tools` and `execution` come from the document.
* The MCP document is trusted operator input, read once at startup. It is not written
  by the model, by a provider, or by a remote server.
* Server credentials live in the environment and are named, never embedded in a request
  the model composes.
* A stdio child sees the OS allowlist plus only the variables listed for it; the
  provider credentials the CLI itself uses are not part of that set.
* Plaintext HTTP needs an explicit trust entry, so an accidental `http://` URL cannot
  silently send headers in the clear.
* A server that fails to start aborts agent construction; a failing call comes back as a
  tool error. Neither path echoes document contents, and the CLI's own message for a
  rejected document stays the generic one above.
* Request headers are not exposed through model-facing configuration APIs. A remote
  server necessarily receives its configured credentials and can echo them in tool
  output; only connect to servers you trust. This is not a sandbox for subprocesses.

The MCP-enabled Rust build requires Rust 1.88 or newer.

## Dependency

The MCP client SDK is pinned by git revision
`372577232ebb7402d6de132cb3c8e26a7f5cf483` rather than a branch or version range, so the
resolved sources are reproducible.

This crate reaches into that revision's public transport API in three ways that a version
bump could break, so check them before changing the revision:

* `StreamableHttpClient` — the custom backend implementing it
  (`rmcp::transport::streamable_http_client`);
* `StreamableHttpClientTransportConfig::retry_config` — assigned directly, because the
  struct is `#[non_exhaustive]` and has no setter for it;
* `SseRetryPolicy` and `SseRetryPolicy::retry` (`rmcp::transport::common::client_side_sse`).

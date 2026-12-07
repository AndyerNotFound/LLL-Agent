# Interactive interface

`lll-agent` with no prompt and a terminal on stdin enters a full-screen chat
interface. With a prompt, piped stdin, or `--plain`, it stays line-oriented.

```
lll-agent --config PATH              # interactive
lll-agent --config PATH --plain      # one line in, one answer out
echo "hello" | lll-agent --config PATH
```

## Keys

| Key | Meaning |
|---|---|
| Enter | send the message |
| Ctrl-J | newline inside the message |
| Ctrl-C | abort the running turn; on an idle empty line, quit |
| Ctrl-D | quit on an idle empty line |
| Esc | discard the draft |
| Ctrl-U | clear the input line |
| Up / Down | history when the draft is one line, cursor movement otherwise |
| Left / Right / Home / End | move inside the input |
| PgUp / PgDn | scroll the conversation |
| `y` / `n` | allow or refuse a pending tool call |

## What the interface shows

- the conversation, scrolled to the newest line unless you scrolled up
- one line per tool call with a marker: `…` running, `?` waiting for you,
  `✓` done, `✗` failed, `⊘` refused
- at most twelve lines of each tool's output, with a count of what was withheld;
  the model still sees all of it
- a status line that carries the approval prompt, an error, or the scroll hint

## Design

The interface holds no terminal handle above `term.rs`. `key`, `wrap`, `editor`,
`transcript` and `app` are pure: they take data and return data, so the whole of
"what does the user see" is unit-tested without a pseudo-terminal.

The agent loop is blocking and owns the conversation, so it runs on a worker
thread. The interface sends messages and decisions, and receives updates. Two
consequences are worth knowing:

- **Tool results do not arrive as deltas.** `run_with_deltas` reports model text
  only, so the interface polls the runtime inbox every frame. Without that, a
  twenty-second tool call would leave the screen blank and the model would appear
  to answer from tools the user never saw.
- **Approval blocks the worker.** The handler sends a request and waits on a
  reply channel. A closed channel, a timeout or a malformed answer all deny: a
  write must never happen because a transport hiccuped.

There is no terminal library. Raw mode is four `libc` calls, the alternate screen
is two escape sequences, and `Drop` restores the previous settings so a panic
does not leave an unusable shell. The cost is no Windows support: there the
interface reports `Unsupported` and the caller is told to use `--plain`.

## Layout arithmetic

`Size::transcript_rows()` is `rows - INPUT_ROWS`, and `INPUT_ROWS` is one border,
two visible input lines and one status line. `draw` writes exactly that many
lines. Both facts are asserted in tests, because the alternate screen does not
scroll: one row too many shifts every line and makes the top of the log
permanently unreachable.

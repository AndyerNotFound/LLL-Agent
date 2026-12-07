# Interactive interface

`lll-agent` with no prompt and a terminal on stdin enters a full-screen chat
interface. With a prompt, piped stdin, or `--plain`, it stays line-oriented.

```sh
lll-agent --config PATH              # interactive
lll-agent --config PATH --plain      # one line in, one answer out
echo "hello" | lll-agent --config PATH
```

## The screen

The interface owns the whole terminal: the alternate screen holds five regions
and nothing is printed above or below them.

```
┌───────────────────────────────────────────────────────┐
│ ○ fast · project                          run-1f3a9c2 │  title bar
├───────────────────────────────────────────────────────┤
│ › how do I run the tests?                             │
│                                                       │  conversation
│   cargo test --workspace                              │
│ ┌───────────────────────────────────────────────────┐ │
│ │ commands · 2/11 · Tab cycles, Esc closes          │ │  completion popup
│ │ › /model [route]     show or switch the model     │ │  (over the log)
│ │   /new               start a new conversation     │ │
│ └───────────────────────────────────────────────────┘ │
├───────────────────────────────────────────────────────┤
│ /mod                                                  │  input box
│                                                       │
├───────────────────────────────────────────────────────┤
│ thinking…                                             │  status line
└───────────────────────────────────────────────────────┘
```

The title bar shows the selected route, the last component of the workspace base
and, right-aligned when it fits, the conversation id. `○` means idle and `●`
means a turn is running.

## Keys

| Key | Meaning |
|---|---|
| Enter | send the message, or run the `/` command |
| Tab | complete, then cycle forward through the candidates |
| Shift-Tab | cycle backwards |
| Up / Down | move through the popup when it is open, history or cursor otherwise |
| Esc | close the popup; on a closed popup, discard the draft |
| Ctrl-J | newline inside the message |
| Ctrl-C | abort the running turn; on an idle empty line, quit |
| Ctrl-D | quit on an idle empty line |
| Ctrl-U | clear the input line |
| Left / Right / Home / End | move inside the input |
| PgUp / PgDn | scroll the conversation |
| `y` / `n` | allow or refuse a pending tool call |

## Tab completion

Completion works exactly like a chat prompt in Minecraft, because that is the
behaviour people already have in their fingers:

- the first Tab filters by what has been typed and accepts the first candidate;
- the next Tab walks the list, Shift-Tab walks back, Up and Down do the same;
- the input line always shows the candidate that is selected, so Enter sends what
  is on screen;
- any other key closes the list, because it changes the text the list was built
  from.

Three kinds of token are completed:

| Token | Source |
|---|---|
| `/name` | the command table in `commands.rs` |
| `/name <arg>` | the routes the client offers, for `/model` |
| `@path` | the workspace file index |

A name is inserted exactly as written, so cycling past `/model` does not end the
list. Type the space yourself and Tab again to complete an argument:
`/mod<Tab>` gives `/model`, `/model <Tab>` gives `/model fast`.

`@` completion matches, in this order: the file name, the end of the path,
anywhere in the path, and finally a subsequence (`@srs` finds `src/model.rs`).
The index is capped at 8192 paths and eight directory levels, skips dot files
and build directories, and is refreshed with `/refresh`.

## File references

`@path` in a message attaches that file to the prompt: the message the user typed
stays in the transcript, and the request carries each file body inside

```
=== src/main.rs ===
…body…
=== end of src/main.rs ===
```

Plain delimiters rather than a Markdown fence, because a body may contain
backticks. The path is resolved through the workspace jail, so `@../outside` is
refused before a byte is read. A file is capped at 32 KiB, a message at 96 KiB, a
binary body is skipped with a notice, and a reference that cannot be read is
reported rather than dropped: a model answering about a file it never saw is
worse than a visible failure.

## Commands

| Command | What it does |
|---|---|
| `/help` | list the commands (`?` is an alias) |
| `/new` | start a new conversation in this process |
| `/clear` | clear the visible view; the model keeps its history |
| `/model [route]` | show the route list, or switch to a route |
| `/providers` | list the routes this session can use |
| `/settings` | show the effective endpoint settings |
| `/workspace [path]` | show the workspace base, or switch to another one |
| `/tools` | list the registered tools |
| `/session` | show the session identifiers |
| `/refresh` | rescan the workspace for `@` references |
| `/render [on\|off]` | turn rich rendering on or off (`LLL_AGENT_RENDER=plain` does the same at startup) |
| `/quit` | leave the interface (`exit` is an alias) |

`help`, `clear`, `render` and `quit` are local: they change the view or the
process. The rest are forwarded to the worker and answered as one block in the
transcript, because the answer lives with the session — the route, the workspace,
the tool registry — and a copy in the interface would be a second truth that
drifts. Commands are refused while a turn runs, with the reason in the status
line; only the local four still work.

A draft that starts with `/` is not automatically a command: `/usr/local is
missing` has more than one word, so it is sent as a message. A single unknown
word such as `/nope` is reported instead, because that is a typo nine times out
of ten.

## What the interface shows

- the conversation, scrolled to the newest line unless you scrolled up
- one line per tool call with a marker: `…` running, `?` waiting for you,
  `✓` done, `✗` failed, `⊘` refused
- at most twelve lines of each tool's output, with a count of what was withheld;
  the model still sees all of it
- a status line that carries the approval prompt, an error, or the scroll hint

## Rich rendering

The answer is Markdown, and it is drawn as Markdown:

| What the model wrote | What is drawn |
|---|---|
| `# heading` | bold, the top one underlined; the `#` is gone |
| `**bold**`, `*italic*`, `~~struck~~` | bold, italic, struck; the markers are gone |
| `` `code` `` | coloured, without the backticks |
| a fenced block | syntax highlighted, indented, without the fence |
| `- item`, `1. item`, `- [x] task` | `•`, `1.`, `[x]`; nested lists are indented |
| `> quote` | a `>` marker on every line |
| `[text](url)` | the text underlined, then the destination dimmed — a terminal cannot make a link clickable |
| a table | aligned columns with a rule under the header |
| `---` | a rule across the width |
| `$x$`, `$$x$$` | the LaTeX source, dimmed and italic |

A terminal cannot typeset a formula, so maths keeps its source rather than
pretending to render it. The delimiters stay on screen for the same reason.

Reasoning is drawn as an aside: every line carries a `>` marker and the whole
block is dimmed and italic, with colour stripped. It is the same renderer as the
answer with one mode changed, so a reasoning block can never drift from prose.

A tool call is a title line — marker, name in bold, arguments dimmed — followed
by its output in a `│` gutter, syntax highlighted from the file the call names.
A `read_file` on `src/main.rs` is highlighted as Rust; output with no path is
sniffed from its first line, so a shebang still works.

The input box styles the draft in place: `**bold**` is drawn bold *including its
asterisks*. Nothing is added or removed, so the cursor arithmetic is exactly
what it was before rich rendering existed.

Syntax highlighting uses `syntect`'s bundled grammars and themes, and every
colour is quantised to the sixteen ANSI slots. A theme's own colours are
truecolour and would override the palette the user chose; sixteen colours leave
the terminal in charge of what "red" means.

### Turning it off

`LLL_AGENT_RENDER=plain` starts the interface without rich rendering, and
`/render` switches it from inside — `/render on`, `/render off`, or `/render`
on its own to toggle. Plain is not a second renderer: it is the wrapper the
interface had before any of this, so it cannot drift from it.

## Design

The interface holds no terminal handle above `term.rs`. `key`, `wrap`, `editor`,
`transcript`, `completion`, `commands`, `render` and `app` are pure: they take
data and return data, so the whole of "what does the user see" is unit-tested
without a pseudo-terminal. `files` touches the disk only in `scan` and `read`,
and both are bounded.

`render` is where rich text lives, split by responsibility: `attr` is the
vocabulary, `span` the unit and the wrapper that preserves attributes,
`markdown` the block renderer, `highlight` the only module that knows `syntect`
exists, and `inline` the byte-offset pass that styles the input box in place.
The one invariant every renderer keeps is that no line is wider than the width
it was given, because the alternate screen does not scroll.

Rendering an entry is memoised by revision, width and mode. Recomputing a
string wrap is cheap; reparsing Markdown and rehighlighting a code block on
every 30 ms tick is not, and the memo is what keeps a long conversation
responsive while a model is still talking.

The agent loop is blocking and owns the conversation, so it runs on a worker
thread. The interface sends messages, commands and decisions, and receives
updates. Three consequences are worth knowing:

- **Tool results do not arrive as deltas.** `run_with_deltas` reports model text
  only, so the interface polls the runtime inbox every frame. Without that, a
  twenty-second tool call would leave the screen blank and the model would appear
  to answer from tools the user never saw.
- **Approval blocks the worker.** The handler sends a request and waits on a
  reply channel. A closed channel, a timeout or a malformed answer all deny: a
  write must never happen because a transport hiccuped.
- **Commands are messages.** `/model`, `/workspace` and `/new` mutate the agent,
  which only the worker may do; the answer comes back as a report. One thread
  owns the state, so the interface can never observe a half-applied change.

There is no terminal library. Raw mode is four `libc` calls, the alternate screen
is two escape sequences, and `Drop` restores the previous settings so a panic
does not leave an unusable shell. The cost is no Windows support: there the
interface reports `Unsupported` and the caller is told to use `--plain`.

## Layout arithmetic

`Size::transcript_rows()` is `rows - HEADER_ROWS - INPUT_ROWS`: one title bar, one
border, two visible input lines and one status line. `draw` writes exactly that
many lines plus the header, and the completion popup is drawn afterwards with
absolute cursor moves so it overlays the log instead of reflowing it. Both facts
are asserted in tests, because the alternate screen does not scroll: one row too
many shifts every line and makes the top of the log permanently unreachable.

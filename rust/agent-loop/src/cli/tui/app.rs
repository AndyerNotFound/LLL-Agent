//! The interactive application: state, keys, and one frame of drawing.
//!
//! The split is deliberate. [`App`] owns all state and every decision, and has
//! no terminal handle; [`draw`] takes a snapshot and writes it. That means the
//! whole interface can be driven in tests by feeding keys and inspecting the
//! state, with no pseudo-terminal involved.
//!
//! # The event loop
//!
//! The loop runs on the main thread and the agent turn runs on a worker, because
//! the agent loop is blocking. They meet at two places:
//!
//! * the worker sends [`Update`] values over a channel, which the main thread
//!   drains before each frame;
//! * approval decisions travel back as a [`Decision`] the worker is blocked on.
//!
//! Nothing else is shared, so there is no lock around the transcript and no way
//! for a slow repaint to stall the model.
//!
//! # Completion
//!
//! Tab completes and then cycles, the way a chat prompt in Minecraft does: the
//! list is fixed when the popup opens, the draft always shows the selected
//! candidate, and Shift-Tab walks back. Any other key invalidates the list,
//! because the text it was filtered from is about to change.
//!
//! The popup is drawn as an overlay on the last rows of the transcript rather
//! than by shrinking it. Shrinking would rewrap the log and move text under the
//! cursor every time a suggestion list appeared.

use super::commands::{self, Invocation};
use super::completion::{self, Popup};
use super::editor::{Editor, Token, TokenKind};
use super::key::Key;
use super::render::{inline, wrap_spans};
use super::transcript::{Entry, Line, Style, Transcript};
use super::world::{Report, World};
use super::wrap;

/// What the worker reports to the interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    /// Assistant text, appended to the current message.
    Delta(String),
    /// Reasoning text, appended to the current reasoning block.
    Reasoning(String),
    /// A tool call started.
    ToolStarted { name: String, arguments: String },
    /// A tool call needs the user's decision.
    ApprovalRequested { name: String },
    /// A tool call finished.
    ToolFinished {
        name: String,
        output: String,
        is_error: bool,
    },
    /// A notice for the user, not for the model.
    Notice(String),
    /// The turn ended.
    Finished { status: String, output: String },
    /// The turn failed in a way the model could not recover from.
    Failed(String),
    /// The answer to a `/command`.
    Report(Report),
    /// A fresh snapshot of the session, for completion and the header.
    World(World),
    /// The conversation restarted: drop the visible history.
    ResetView,
}

/// The user's answer to an approval request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Approve,
    Deny(String),
}

/// What the main loop should do after a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Redraw only.
    None,
    /// Send this message and start a turn.
    Submit(String),
    /// Answer the pending approval.
    Decide(Decision),
    /// Run a `/command` the session has to answer.
    Command(Invocation),
    /// Ask the worker to stop the current turn.
    Abort,
    /// Leave the program.
    Quit,
}

/// The whole interface state.
pub struct App {
    transcript: Transcript,
    editor: Editor,
    /// The tool waiting for a decision, if any.
    pending_approval: Option<String>,
    /// Whether a turn is running, which changes what Enter and Ctrl-C do.
    busy: bool,
    /// The last status line, shown under the input box.
    status: String,
    /// Whether the user has asked to leave.
    quit: bool,
    /// Column width of the terminal, refreshed on resize.
    width: usize,
    /// Height of the transcript area, refreshed on resize.
    height: usize,
    /// What the session is, for completion and the header.
    world: World,
    /// The open completion popup, if any.
    popup: Option<Popup>,
    /// Whether Markdown, syntax highlighting and the input box's inline styles
    /// are drawn. `/render` and `LLL_AGENT_RENDER=plain` turn them off, which
    /// falls back to the wrapper the interface had before any of this existed.
    rich: bool,
}

impl App {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            transcript: Transcript::new(),
            editor: Editor::new(),
            pending_approval: None,
            busy: false,
            status: String::new(),
            quit: false,
            width,
            height,
            world: World::default(),
            popup: None,
            rich: true,
        }
    }

    /// Turn rich rendering on or off.
    pub fn set_rich(&mut self, rich: bool) {
        self.rich = rich;
    }

    pub fn is_rich(&self) -> bool {
        self.rich
    }

    /// Apply a new terminal size.
    ///
    /// The scroll offset is clamped again because a narrower terminal wraps into
    /// more lines, and an offset that was valid at the old width can point past
    /// the top.
    pub fn resize(&mut self, width: usize, height: usize) {
        self.width = width.max(1);
        self.height = height;
        let (_, max_offset) = self
            .transcript
            .viewport_with(self.width, self.height, self.rich);
        self.transcript.scroll_up(0, max_offset);
    }

    /// Replace the snapshot the interface works from.
    pub fn set_world(&mut self, world: World) {
        self.world = world;
    }

    pub fn world(&self) -> &World {
        &self.world
    }

    pub fn transcript(&self) -> &Transcript {
        &self.transcript
    }

    /// Mutable access, for the caller that owns scrolling.
    pub fn transcript_mut(&mut self) -> &mut Transcript {
        &mut self.transcript
    }

    pub fn editor(&self) -> &Editor {
        &self.editor
    }

    pub fn pending_approval(&self) -> Option<&str> {
        self.pending_approval.as_deref()
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// The open completion popup, if any.
    pub fn popup(&self) -> Option<&Popup> {
        self.popup.as_ref()
    }

    /// Handle one key.
    ///
    /// Approval and running are mutually exclusive modes: while a decision is
    /// pending, `y`/`n` answer it and typing does not reach the editor, because
    /// a stray `n` meant for the message would otherwise silently refuse a write.
    pub fn handle(&mut self, key: Key) -> Action {
        if self.pending_approval.is_some() {
            return self.handle_approval(key);
        }
        match key {
            Key::Tab => return self.complete(false),
            Key::Backtab => return self.complete(true),
            // While the list is open, Up and Down move through it. The list only
            // exists after a Tab, so this cannot shadow history recall.
            Key::Up if self.popup.is_some() => {
                self.walk(true);
                return Action::None;
            }
            Key::Down if self.popup.is_some() => {
                self.walk(false);
                return Action::None;
            }
            Key::Escape if self.popup.is_some() => {
                // The first Escape closes the list; the next one clears the
                // draft, so dismissing a suggestion never costs typing.
                self.popup = None;
                return Action::None;
            }
            _ => {}
        }
        // Every other key changes the text the candidates were filtered from.
        self.popup = None;
        match key {
            Key::Interrupt => {
                if self.busy {
                    Action::Abort
                } else if self.editor.is_empty() {
                    self.quit = true;
                    Action::Quit
                } else {
                    self.editor.clear();
                    Action::None
                }
            }
            Key::Eof => {
                if self.editor.is_empty() && !self.busy {
                    self.quit = true;
                    Action::Quit
                } else {
                    Action::None
                }
            }
            Key::Enter => {
                // A command is answered before the busy check: `/help`, `/clear`
                // and `/quit` are local, and refusing them mid-turn would be a
                // lie about who is busy.
                if let Some(action) = self.enter_command() {
                    return action;
                }
                if self.busy {
                    // Refusing the send is better than dropping the text: the
                    // user can keep editing and press Enter again later.
                    self.status = "a turn is running; wait or press Ctrl-C".into();
                    return Action::None;
                }
                match self.editor.submit() {
                    Some(text) => {
                        self.transcript.push(Entry::User(text.clone()));
                        self.transcript.scroll_to_bottom();
                        self.busy = true;
                        self.status = "thinking…".into();
                        Action::Submit(text)
                    }
                    None => Action::None,
                }
            }
            Key::Newline => {
                self.editor.insert('\n');
                Action::None
            }
            Key::Char(character) => {
                self.editor.insert(character);
                Action::None
            }
            Key::Backspace => {
                self.editor.backspace();
                Action::None
            }
            Key::Delete => {
                self.editor.delete();
                Action::None
            }
            Key::Left => {
                self.editor.left();
                Action::None
            }
            Key::Right => {
                self.editor.right();
                Action::None
            }
            Key::Home => {
                self.editor.home();
                Action::None
            }
            Key::End => {
                self.editor.end();
                Action::None
            }
            Key::Up => {
                // Up recalls history only when there is no newline to move over;
                // in a multi-line draft the cursor should move first.
                if self.editor.text().contains('\n') {
                    self.editor.up_line();
                } else {
                    self.editor.history_previous();
                }
                Action::None
            }
            Key::Down => {
                if self.editor.text().contains('\n') {
                    self.editor.down_line();
                } else {
                    self.editor.history_next();
                }
                Action::None
            }
            Key::PageUp => {
                let (_, max_offset) = self
                    .transcript
                    .viewport_with(self.width, self.height, self.rich);
                self.transcript.scroll_up(self.height, max_offset);
                Action::None
            }
            Key::PageDown => {
                self.transcript.scroll_down(self.height);
                Action::None
            }
            Key::ClearLine => {
                self.editor.clear();
                Action::None
            }
            Key::Redraw => Action::None,
            // Tab and Backtab were answered above; these arms exist because the
            // match has to be exhaustive.
            Key::Tab | Key::Backtab => Action::None,
            Key::Escape => {
                // Escape cancels an in-progress draft, which is the least
                // destructive meaning available: it never loses a sent message.
                if !self.editor.is_empty() {
                    self.editor.clear();
                }
                Action::None
            }
        }
    }

    fn handle_approval(&mut self, key: Key) -> Action {
        let name = self.pending_approval.clone().unwrap_or_default();
        match key {
            Key::Char('y') | Key::Char('Y') => {
                self.transcript.resolve_approval(&name, true);
                self.pending_approval = None;
                self.status = "approved".into();
                Action::Decide(Decision::Approve)
            }
            Key::Char('n') | Key::Char('N') => {
                self.transcript.resolve_approval(&name, false);
                self.pending_approval = None;
                self.status = "denied".into();
                Action::Decide(Decision::Deny("denied by the user".into()))
            }
            Key::Interrupt => {
                self.transcript.resolve_approval(&name, false);
                self.pending_approval = None;
                self.status = "denied".into();
                Action::Decide(Decision::Deny("interrupted by the user".into()))
            }
            _ => {
                self.status = format!("{name} is waiting: y to allow, n to refuse");
                Action::None
            }
        }
    }

    /// Open the completion popup, or move through the one that is open.
    fn complete(&mut self, backwards: bool) -> Action {
        if self.popup.is_some() {
            self.walk(backwards);
            return Action::None;
        }
        let Some(token) = self.editor.token() else {
            // Nothing to complete. A Tab is still the two spaces it has always
            // inserted, which is what someone indenting a draft expects.
            self.editor.insert_str("  ");
            return Action::None;
        };
        let candidates = self.candidates(&token);
        let Some(popup) = Popup::open(
            token.kind.into(),
            token.query.clone(),
            candidates,
            token.span,
        ) else {
            // An empty list is a real answer. Typing spaces into a path instead
            // would be a silent bug, so say what was searched for.
            self.status = match token.kind {
                TokenKind::Command => format!("no command matches /{}", token.query),
                // Nothing after a command name is not a failed search: the
                // command simply has nothing to offer here.
                TokenKind::Argument if token.query.is_empty() => {
                    "this command has nothing to complete".to_owned()
                }
                TokenKind::Argument => format!("no argument matches {}", token.query),
                TokenKind::Mention => format!("no file matches @{}", token.query),
            };
            return Action::None;
        };
        self.popup = Some(popup);
        self.apply_selection();
        Action::None
    }

    /// Move the selection and put it in the draft.
    fn walk(&mut self, previous: bool) {
        if let Some(popup) = self.popup.as_mut() {
            if previous {
                popup.retreat();
            } else {
                popup.advance();
            }
        }
        self.apply_selection();
    }

    /// Write the selected candidate into the editor.
    ///
    /// The draft always shows what Enter would send, which is why the selection
    /// is applied on every move rather than on accept: a list that highlights one
    /// thing while the input holds another is a trap.
    fn apply_selection(&mut self) {
        let selection = self.popup.as_ref().and_then(|popup| {
            popup
                .selected()
                .map(|candidate| (candidate.insert.clone(), popup.span(), popup.kind()))
        });
        let Some((insert, span, kind)) = selection else {
            self.popup = None;
            return;
        };
        if !self.editor.replace_span(span, &insert) {
            self.popup = None;
            return;
        }
        // The accepted text has a different length, so the span the next Tab
        // replaces is whatever the editor holds now. A different token kind means
        // the completion moved on — a command name became an argument — and the
        // list no longer describes the text.
        let next = self
            .editor
            .token()
            .filter(|token| completion::Kind::from(token.kind) == kind)
            .map(|token| token.span);
        match next {
            Some(span) => {
                if let Some(popup) = self.popup.as_mut() {
                    popup.set_span(span);
                }
            }
            None => self.popup = None,
        }
    }

    /// The candidates for one token, already ranked.
    fn candidates(&self, token: &Token) -> Vec<completion::Candidate> {
        match token.kind {
            TokenKind::Command => completion::rank(commands::candidates(), &token.query),
            TokenKind::Argument => {
                let Some(command) = token.command.as_deref() else {
                    return Vec::new();
                };
                completion::rank(
                    commands::argument_candidates(command, &self.world.routes),
                    &token.query,
                )
            }
            TokenKind::Mention => super::files::candidates(
                &self.world.files,
                &token.query,
                completion::MAX_CANDIDATES,
            ),
        }
    }

    /// Act on a draft that is a `/` command, or `None` when it is a message.
    fn enter_command(&mut self) -> Option<Action> {
        let text = self.editor.text();
        let trimmed = text.trim();
        let rest = trimmed.strip_prefix('/')?;
        let (name, argument) = match rest.find(char::is_whitespace) {
            Some(index) => (&rest[..index], rest[index..].trim()),
            None => (rest, ""),
        };
        if name.is_empty() {
            // A bare slash is a request for the list, not an error.
            self.editor.clear();
            self.show(commands::help_report());
            return Some(Action::None);
        }
        let Some(command) = commands::find(name) else {
            if argument.is_empty() {
                self.editor.clear();
                self.status = format!("unknown command /{name} — /help lists them");
                return Some(Action::None);
            }
            // More than one word after the slash: this is a path or a message,
            // not a mistyped command, so it goes to the model untouched.
            return None;
        };
        let name = command.name;
        match name {
            "help" => {
                self.editor.clear();
                self.show(commands::help_report());
                Some(Action::None)
            }
            "clear" => {
                self.editor.clear();
                self.transcript = Transcript::new();
                Some(Action::None)
            }
            "render" => {
                // A view setting, so it is answered even while a turn runs: the
                // one thing the user may want mid-answer is to read the answer
                // as plain text. The draft is kept when the argument is wrong,
                // because refusing is not worth losing what was typed.
                let wanted = match argument {
                    "on" | "rich" => Some(true),
                    "off" | "plain" => Some(false),
                    "" => Some(!self.rich),
                    _ => None,
                };
                match wanted {
                    Some(rich) => {
                        self.editor.clear();
                        self.popup = None;
                        self.rich = rich;
                        self.status =
                            format!("rich rendering {}", if rich { "on" } else { "off" });
                    }
                    None => self.status = "/render takes on or off".into(),
                }
                Some(Action::None)
            }
            "quit" => {
                self.editor.clear();
                self.quit = true;
                Some(Action::Quit)
            }
            _ if self.busy => {
                // The worker is inside a turn and cannot answer; saying so beats
                // a command that appears to be ignored until the answer lands.
                self.status = if command.mutates {
                    format!("/{name} changes the session; wait for this turn or press Ctrl-C")
                } else {
                    format!("/{name} answers when this turn ends")
                };
                Some(Action::None)
            }
            _ => {
                self.editor.clear();
                self.popup = None;
                Some(Action::Command(Invocation {
                    name: name.to_owned(),
                    argument: argument.to_owned(),
                }))
            }
        }
    }

    /// Put a report in the transcript as one block.
    fn show(&mut self, report: Report) {
        self.transcript.push(Entry::Report {
            title: report.title,
            lines: report.lines,
            failed: report.failed,
        });
        self.transcript.scroll_to_bottom();
    }

    /// Apply one update from the worker.
    pub fn apply(&mut self, update: Update) {
        match update {
            Update::Delta(text) => self.transcript.push_assistant_delta(&text),
            Update::Reasoning(text) => self.transcript.push_reasoning_delta(&text),
            Update::ToolStarted { name, arguments } => {
                self.transcript.start_tool(&name, &arguments);
            }
            Update::ApprovalRequested { name } => {
                self.transcript.request_approval(&name);
                self.pending_approval = Some(name);
                // The keyboard belongs to the decision now: a list of
                // suggestions under a blocking question is a lie about what Tab
                // would do.
                self.popup = None;
            }
            Update::ToolFinished {
                name,
                output,
                is_error,
            } => {
                self.transcript.finish_tool(&name, &output, is_error);
            }
            Update::Notice(text) => self.transcript.push(Entry::Notice(text)),
            Update::Report(report) => self.show(report),
            Update::World(world) => self.world = world,
            Update::ResetView => {
                self.transcript = Transcript::new();
                self.popup = None;
            }
            Update::Finished { status, output } => {
                if status != "completed" {
                    self.transcript
                        .push(Entry::Notice(format!("turn ended: {status}")));
                }
                if !output.is_empty() && self.transcript.entries().is_empty() {
                    self.transcript.push_assistant_delta(&output);
                }
                self.busy = false;
                self.status.clear();
            }
            Update::Failed(text) => {
                self.transcript.push(Entry::Error(text));
                self.busy = false;
                self.status.clear();
            }
        }
    }

    /// Remember a submitted message for the Up arrow.
    pub fn remember(&mut self, message: &str) {
        let mut history = self
            .transcript
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                Entry::User(text) => Some(text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        // The newest message is the one just submitted, which is already in the
        // transcript; `message` is only used when it is not, which happens when
        // a caller submits without pushing the entry first.
        if history.last().map(String::as_str) != Some(message) {
            history.push(message.to_owned());
        }
        self.editor.set_history(history);
    }

    /// The frame to draw, as styled lines plus where to put the cursor.
    pub fn frame(&self) -> Frame {
        let (lines, _) = self
            .transcript
            .viewport_with(self.width, self.height, self.rich);
        let input_width = self.width.saturating_sub(2).max(1);
        let text = self.editor.text();
        // The draft is wrapped with the same rules the cursor is placed by, so
        // the two can never disagree about where a row starts. In rich mode the
        // spans carry the inline styles; either way the text of every row is
        // what `wrap::wrap` would have produced.
        let input: Vec<Line> = if self.rich {
            wrap_spans(&inline::spans(&text), input_width)
                .into_iter()
                .map(|spans| Line::new(Style::Assistant, spans))
                .collect()
        } else {
            wrap::wrap(&text, input_width)
                .into_iter()
                .map(|line| Line::plain(Style::Assistant, line))
                .collect()
        };
        // The cursor is placed by its position in the *wrapped* text, not by
        // counting newlines: the box soft-wraps, so a long line occupies several
        // visual rows and a newline count would put the cursor on the wrong one.
        let (cursor_line, cursor_column) =
            visual_cursor(&text, self.editor.byte_offset(), input_width);
        Frame {
            header: self.header(),
            lines,
            input,
            cursor_line,
            cursor_column,
            status: self.status.clone(),
            pending: self.pending_approval.clone(),
            following: self.transcript.is_following(),
            panel: self
                .popup
                .as_ref()
                .map(|popup| popup.lines(self.width, self.panel_rows()))
                .unwrap_or_default(),
        }
    }

    /// Rows the popup may use.
    ///
    /// Two rows of conversation stay visible under the list, so a suggestion
    /// list can never make the screen look like it has nothing to say.
    fn panel_rows(&self) -> usize {
        completion::MAX_ROWS.min(self.height.saturating_sub(2))
    }

    /// The title bar: what this session is bound to.
    fn header(&self) -> String {
        let marker = if self.busy { "●" } else { "○" };
        let root = match self.world.workspace.as_deref() {
            Some(path) => short_root(path),
            None => "no workspace".to_owned(),
        };
        let left = format!("{marker} {} · {root}", self.world.model_name());
        compose_header(&left, &self.world.conversation, self.width)
    }
}

/// The last path component, or the whole path when there is none.
///
/// A title bar has one line and a full path can be most of it; the directory the
/// session runs in is what a person recognises, not the route to it.
fn short_root(path: &str) -> String {
    match std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
    {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => path.to_owned(),
    }
}

/// Compose `left` and `right` into one line, right-aligning the second when both
/// fit and dropping it when they do not.
fn compose_header(left: &str, right: &str, width: usize) -> String {
    let left_width = wrap::width(left);
    let right_width = wrap::width(right);
    if right.is_empty() || left_width + right_width + 2 > width {
        return wrap::truncate(left, width);
    }
    let padding = width - left_width - right_width;
    format!("{left}{}{right}", " ".repeat(padding))
}

/// Where the cursor sits after the input has been soft-wrapped.
///
/// `offset` is a byte offset into `text`. The result is a zero-based visual row
/// and a zero-based column, both measured the way the renderer draws: wide
/// characters take two columns and a wrap starts a new row.
///
/// Wrapping is recomputed here rather than read off the wrapped lines because
/// the cursor can sit between two characters that ended up on different rows.
fn visual_cursor(text: &str, offset: usize, width: usize) -> (usize, usize) {
    let width = width.max(1);
    let mut row = 0;
    let mut column = 0;
    for (index, character) in text.char_indices() {
        if index >= offset {
            break;
        }
        if character == '\n' {
            row += 1;
            column = 0;
            continue;
        }
        let character_width = wrap::char_width(character);
        if column + character_width > width {
            row += 1;
            column = 0;
        }
        column += character_width;
    }
    // A cursor exactly at the wrap boundary belongs to the next row, which is
    // where the next character will be drawn.
    if column >= width {
        row += 1;
        column = 0;
    }
    (row, column)
}

/// One frame, ready to draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// The title bar, truncated by the renderer.
    pub header: String,
    pub lines: Vec<Line>,
    /// The draft, wrapped and styled. Its text is what the cursor is placed
    /// against, so the rows must break exactly where `wrap::wrap` breaks.
    pub input: Vec<Line>,
    pub cursor_line: usize,
    pub cursor_column: usize,
    pub status: String,
    pub pending: Option<String>,
    pub following: bool,
    /// Popup rows, drawn over the bottom of the transcript. Empty when closed.
    pub panel: Vec<Line>,
}

/// Draw one frame.
///
/// The whole screen is redrawn rather than diffed. A terminal repaint of a few
/// thousand characters is far cheaper than the bookkeeping needed to know which
/// cells changed, and the input line moves the cursor anyway.
///
/// Every row is written exactly once, in order, except the popup: it is placed
/// with absolute cursor moves after the rest of the screen, so it overlays the
/// log instead of pushing it around.
pub fn draw<W: std::io::Write>(
    out: &mut W,
    frame: &Frame,
    size: super::term::Size,
) -> std::io::Result<()> {
    use super::term::{write_line, HEADER_ROWS, VISIBLE_INPUT_LINES};

    out.write_all(b"\x1b[H")?;

    // The title bar.
    out.write_all(b"\x1b[2K")?;
    write_line(
        out,
        &Line::plain(Style::Header, wrap::truncate(&frame.header, size.columns)),
    )?;
    out.write_all(b"\r\n")?;

    for row in 0..size.transcript_rows() {
        out.write_all(b"\x1b[2K")?;
        if let Some(line) = frame.lines.get(row) {
            write_line(out, line)?;
        }
        out.write_all(b"\r\n")?;
    }

    // The input box: a border, the visible input lines, then the status. The
    // three together are exactly `INPUT_ROWS`, which is what keeps the total
    // written line count equal to the terminal height.
    out.write_all(b"\x1b[2K")?;
    out.write_all("─".repeat(size.columns).as_bytes())?;
    out.write_all(b"\r\n")?;

    // A draft longer than the box scrolls inside it, so the cursor's own line is
    // what decides which slice is shown.
    let first_visible = frame
        .cursor_line
        .saturating_sub(VISIBLE_INPUT_LINES.saturating_sub(1));
    for offset in 0..VISIBLE_INPUT_LINES {
        out.write_all(b"\x1b[2K")?;
        if let Some(line) = frame.input.get(first_visible + offset) {
            out.write_all(b" ")?;
            write_line(out, line)?;
        }
        out.write_all(b"\r\n")?;
    }

    out.write_all(b"\x1b[2K")?;
    let hint = if let Some(name) = &frame.pending {
        format!("{name}: y allow, n refuse")
    } else if !frame.status.is_empty() {
        frame.status.clone()
    } else if frame.following {
        String::new()
    } else {
        "scrolled up · PgDn to follow".into()
    };
    out.write_all(wrap::truncate(&hint, size.columns).as_bytes())?;

    // The popup covers the last rows of the log. Its row numbers are absolute,
    // so nothing above it moves when it appears or disappears.
    let visible = frame.panel.len().min(size.transcript_rows());
    let first = HEADER_ROWS + size.transcript_rows() - visible;
    for (offset, line) in frame.panel.iter().take(visible).enumerate() {
        let row = first + offset;
        out.write_all(format!("\x1b[{};1H", row + 1).as_bytes())?;
        out.write_all(b"\x1b[2K")?;
        write_line(out, line)?;
    }

    // Put the cursor back inside the box. The row is clamped to the visible
    // slice so a long draft cannot move the cursor onto the status line or past
    // the bottom of the screen.
    let cursor_row = frame.cursor_line.saturating_sub(first_visible);
    let row = HEADER_ROWS
        + size.transcript_rows()
        + 1
        + cursor_row.min(VISIBLE_INPUT_LINES.saturating_sub(1));
    let column = 1 + frame.cursor_column;
    out.write_all(format!("\x1b[{};{}H", row + 1, column + 1).as_bytes())?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::super::transcript::Style;
    use super::*;

    fn app() -> App {
        App::new(40, 6)
    }

    fn typed(app: &mut App, text: &str) {
        for character in text.chars() {
            app.handle(Key::Char(character));
        }
    }

    fn world() -> World {
        World {
            model: "fast".into(),
            routes: vec!["fast".into(), "deep".into()],
            tools: vec!["calc".into(), "echo".into()],
            workspace: Some("/work/project".into()),
            session: "cli".into(),
            agent: "main".into(),
            conversation: "run-1".into(),
            files: vec!["src/main.rs".into(), "src/model.rs".into()],
        }
    }

    #[test]
    fn typing_reaches_the_editor() {
        let mut app = app();
        typed(&mut app, "hi");
        assert_eq!(app.editor().text(), "hi");
    }

    #[test]
    fn enter_submits_and_clears_the_editor() {
        let mut app = app();
        typed(&mut app, "hello");
        assert_eq!(app.handle(Key::Enter), Action::Submit("hello".to_owned()));
        assert!(app.editor().is_empty());
        assert!(app.is_busy());
    }

    #[test]
    fn a_blank_enter_does_nothing() {
        let mut app = app();
        assert_eq!(app.handle(Key::Enter), Action::None);
        assert!(!app.is_busy());
    }

    #[test]
    fn enter_while_busy_keeps_the_draft_and_says_why() {
        let mut app = app();
        typed(&mut app, "first");
        app.handle(Key::Enter);
        typed(&mut app, "second");
        assert_eq!(app.handle(Key::Enter), Action::None);
        assert_eq!(app.editor().text(), "second");
        assert!(app.status().contains("turn is running"));
    }

    #[test]
    fn ctrl_c_aborts_a_running_turn() {
        let mut app = app();
        typed(&mut app, "x");
        app.handle(Key::Enter);
        assert_eq!(app.handle(Key::Interrupt), Action::Abort);
    }

    #[test]
    fn ctrl_c_clears_a_draft_before_quitting() {
        let mut app = app();
        typed(&mut app, "draft");
        assert_eq!(app.handle(Key::Interrupt), Action::None);
        assert!(app.editor().is_empty());
        assert_eq!(app.handle(Key::Interrupt), Action::Quit);
    }

    #[test]
    fn ctrl_d_quits_only_on_an_empty_idle_line() {
        let mut app = app();
        typed(&mut app, "x");
        assert_eq!(app.handle(Key::Eof), Action::None);
        app.handle(Key::ClearLine);
        assert_eq!(app.handle(Key::Eof), Action::Quit);
    }

    #[test]
    fn ctrl_j_inserts_a_newline_instead_of_sending() {
        let mut app = app();
        typed(&mut app, "a");
        app.handle(Key::Newline);
        typed(&mut app, "b");
        assert_eq!(app.editor().text(), "a\nb");
        assert!(!app.is_busy());
    }

    #[test]
    fn escape_clears_the_draft_without_sending() {
        let mut app = app();
        typed(&mut app, "draft");
        assert_eq!(app.handle(Key::Escape), Action::None);
        assert!(app.editor().is_empty());
        assert!(!app.is_busy());
    }

    #[test]
    fn an_approval_is_answered_with_y_or_n() {
        let mut app = app();
        app.apply(Update::ToolStarted {
            name: "write_file".into(),
            arguments: "{}".into(),
        });
        app.apply(Update::ApprovalRequested {
            name: "write_file".into(),
        });
        assert_eq!(app.pending_approval(), Some("write_file"));
        assert_eq!(
            app.handle(Key::Char('y')),
            Action::Decide(Decision::Approve)
        );
        assert_eq!(app.pending_approval(), None);
    }

    #[test]
    fn a_denial_carries_a_reason() {
        let mut app = app();
        app.apply(Update::ToolStarted {
            name: "write_file".into(),
            arguments: "{}".into(),
        });
        app.apply(Update::ApprovalRequested {
            name: "write_file".into(),
        });
        assert_eq!(
            app.handle(Key::Char('n')),
            Action::Decide(Decision::Deny("denied by the user".into()))
        );
    }

    #[test]
    fn typing_while_an_approval_is_pending_does_not_reach_the_editor() {
        let mut app = app();
        app.apply(Update::ToolStarted {
            name: "write_file".into(),
            arguments: "{}".into(),
        });
        app.apply(Update::ApprovalRequested {
            name: "write_file".into(),
        });
        app.handle(Key::Char('x'));
        assert!(app.editor().is_empty());
        assert_eq!(app.pending_approval(), Some("write_file"));
    }

    #[test]
    fn a_pending_approval_explains_itself_in_the_status() {
        let mut app = app();
        app.apply(Update::ToolStarted {
            name: "write_file".into(),
            arguments: "{}".into(),
        });
        app.apply(Update::ApprovalRequested {
            name: "write_file".into(),
        });
        app.handle(Key::Char('z'));
        assert!(app.status().contains("y to allow"));
    }

    #[test]
    fn a_delta_lands_in_the_transcript() {
        let mut app = app();
        app.apply(Update::Delta("hello".into()));
        assert_eq!(
            app.transcript().entries()[0],
            Entry::Assistant("hello".into())
        );
    }

    #[test]
    fn a_finished_turn_clears_busy() {
        let mut app = app();
        typed(&mut app, "x");
        app.handle(Key::Enter);
        app.apply(Update::Finished {
            status: "completed".into(),
            output: "x".into(),
        });
        assert!(!app.is_busy());
    }

    #[test]
    fn a_failed_turn_is_shown_as_an_error() {
        let mut app = app();
        typed(&mut app, "x");
        app.handle(Key::Enter);
        app.apply(Update::Failed("boom".into()));
        assert!(!app.is_busy());
        assert!(app
            .transcript()
            .entries()
            .iter()
            .any(|entry| matches!(entry, Entry::Error(text) if text == "boom")));
    }

    #[test]
    fn an_incomplete_turn_is_reported_as_a_notice() {
        let mut app = app();
        typed(&mut app, "x");
        app.handle(Key::Enter);
        app.apply(Update::Finished {
            status: "max_steps".into(),
            output: String::new(),
        });
        assert!(app
            .transcript()
            .entries()
            .iter()
            .any(|entry| matches!(entry, Entry::Notice(text) if text.contains("max_steps"))));
    }

    #[test]
    fn a_resize_reclamps_the_scroll() {
        let mut app = App::new(40, 20);
        // One paragraph per delta, so the entry is long in both modes: rich
        // rendering folds consecutive lines of one paragraph into one block.
        for index in 0..30 {
            app.apply(Update::Delta(format!("line {index}\n\n")));
        }
        let (_, max_offset) = app.transcript().viewport_with(40, 20, app.is_rich());
        app.transcript_mut().scroll_up(1000, max_offset);
        assert!(app.transcript().scroll() > 0);
        app.resize(40, 100);
        let (_, new_max) = app.transcript().viewport_with(40, 100, app.is_rich());
        assert!(app.transcript().scroll() <= new_max);
    }

    #[test]
    fn page_up_and_down_scroll_the_transcript() {
        let mut app = App::new(40, 4);
        for index in 0..30 {
            app.apply(Update::Delta(format!("line {index}\n")));
        }
        app.handle(Key::PageUp);
        assert!(!app.transcript().is_following());
        app.handle(Key::PageDown);
        assert!(app.transcript().is_following());
    }

    #[test]
    fn the_frame_places_the_cursor_after_the_text() {
        let mut app = app();
        typed(&mut app, "abc");
        let frame = app.frame();
        assert_eq!(frame.cursor_line, 0);
        assert_eq!(frame.cursor_column, 3);
        assert_eq!(
            frame.input.iter().map(Line::text).collect::<Vec<_>>(),
            vec!["abc".to_owned()]
        );
    }

    #[test]
    fn the_draft_is_styled_in_place_without_changing_its_text() {
        let mut app = app();
        typed(&mut app, "say **this** now");
        let frame = app.frame();
        assert_eq!(
            frame.input.iter().map(Line::text).collect::<Vec<_>>(),
            vec!["say **this** now".to_owned()],
            "the markers stay on screen, so the cursor arithmetic is untouched"
        );
        assert!(frame.input[0]
            .spans
            .iter()
            .any(|span| span.attr.bold && span.text.contains("this")));
    }

    #[test]
    fn plain_rendering_leaves_the_draft_unstyled() {
        let mut app = app();
        app.set_rich(false);
        typed(&mut app, "say **this** now");
        let frame = app.frame();
        assert!(frame.input[0].spans.iter().all(|span| span.attr.is_none()));
    }

    #[test]
    fn the_frame_wraps_a_long_input_and_tracks_the_cursor_line() {
        let mut app = App::new(10, 6);
        typed(&mut app, "abcdefghijkl");
        let frame = app.frame();
        assert!(frame.input.len() > 1, "{:?}", frame.input);
        // Twelve characters in an eight-column box: eight fit, four wrap.
        assert_eq!(frame.cursor_line, 1);
        assert_eq!(frame.cursor_column, 4);
    }

    #[test]
    fn a_newline_in_the_draft_moves_the_cursor_to_the_next_row() {
        let mut app = App::new(40, 6);
        typed(&mut app, "ab");
        app.handle(Key::Newline);
        typed(&mut app, "cd");
        let frame = app.frame();
        assert_eq!(frame.cursor_line, 1);
        assert_eq!(frame.cursor_column, 2);
    }

    #[test]
    fn a_wide_character_advances_the_cursor_by_two_columns() {
        let mut app = App::new(40, 6);
        typed(&mut app, "你好");
        let frame = app.frame();
        assert_eq!(frame.cursor_column, 4);
    }

    #[test]
    fn the_cursor_wraps_when_the_line_is_exactly_full() {
        // Exactly ten columns in a ten-column box: the cursor belongs to the
        // next row, which is where the next character would be drawn.
        let (row, column) = visual_cursor("abcdefghij", 10, 10);
        assert_eq!((row, column), (1, 0));
    }

    #[test]
    fn a_frame_carries_the_pending_tool_name() {
        let mut app = app();
        app.apply(Update::ToolStarted {
            name: "write_file".into(),
            arguments: "{}".into(),
        });
        app.apply(Update::ApprovalRequested {
            name: "write_file".into(),
        });
        assert_eq!(app.frame().pending.as_deref(), Some("write_file"));
    }

    #[test]
    fn drawing_emits_the_transcript_input_and_status() {
        let mut app = app();
        app.apply(Update::Delta("hello".into()));
        typed(&mut app, "draft");
        let frame = app.frame();
        let mut out = Vec::new();
        draw(
            &mut out,
            &frame,
            super::super::term::Size {
                columns: 40,
                rows: 12,
            },
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("hello"), "{text}");
        assert!(text.contains("draft"), "{text}");
        assert!(text.contains("\x1b[H"), "the cursor homes first: {text}");
    }

    #[test]
    fn drawing_a_scrolled_view_says_how_to_resume_following() {
        let mut app = App::new(40, 3);
        for index in 0..20 {
            app.apply(Update::Delta(format!("line {index}\n")));
        }
        app.handle(Key::PageUp);
        let frame = app.frame();
        let mut out = Vec::new();
        draw(
            &mut out,
            &frame,
            super::super::term::Size {
                columns: 60,
                rows: 12,
            },
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("PgDn"), "{text}");
    }

    #[test]
    fn drawing_styles_the_user_and_the_assistant_differently() {
        let mut app = app();
        typed(&mut app, "mine");
        app.handle(Key::Enter);
        app.apply(Update::Delta("theirs".into()));
        let frame = app.frame();
        assert!(frame.lines.iter().any(|line| line.style == Style::User));
        assert!(frame
            .lines
            .iter()
            .any(|line| line.style == Style::Assistant && line.text() == "theirs"));
    }

    #[test]
    fn drawing_writes_exactly_the_terminal_height() {
        // The alternate screen does not scroll: one row too many and every line
        // shifts, leaving the top of the log permanently unreachable.
        let size = super::super::term::Size {
            columns: 40,
            rows: 12,
        };
        let mut app = App::new(40, size.transcript_rows());
        app.apply(Update::Delta("hello".into()));
        typed(&mut app, "a\nb");
        let frame = app.frame();
        let mut out = Vec::new();
        draw(&mut out, &frame, size).unwrap();
        let text = String::from_utf8(out).unwrap();
        // Every written line ends with CRLF except the last, which is replaced by
        // the cursor move; counting CRLF therefore counts all but the final row.
        let newlines = text.matches("\r\n").count();
        assert_eq!(
            newlines,
            size.rows - 1,
            "wrote {newlines} line breaks for {} rows: {text:?}",
            size.rows
        );
    }

    #[test]
    fn a_long_draft_scrolls_inside_the_input_box() {
        let size = super::super::term::Size {
            columns: 20,
            rows: 12,
        };
        let mut app = App::new(20, size.transcript_rows());
        typed(&mut app, "one\ntwo\nthree\nfour");
        let frame = app.frame();
        assert_eq!(frame.cursor_line, 3);
        let mut out = Vec::new();
        draw(&mut out, &frame, size).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("four"),
            "the cursor's line must be visible: {text}"
        );
        assert!(
            !text.contains("one"),
            "the first line scrolls out of a two-line box: {text}"
        );
    }

    #[test]
    fn history_recall_uses_submitted_messages() {
        let mut app = app();
        typed(&mut app, "one");
        app.handle(Key::Enter);
        app.apply(Update::Finished {
            status: "completed".into(),
            output: String::new(),
        });
        app.remember("one");
        app.handle(Key::Up);
        assert_eq!(app.editor().text(), "one");
    }

    #[test]
    fn tab_completes_a_command_name() {
        let mut app = app();
        typed(&mut app, "/hel");
        assert_eq!(app.handle(Key::Tab), Action::None);
        assert_eq!(app.editor().text(), "/help");
        assert!(app.popup().is_some());
    }

    #[test]
    fn tab_opens_the_list_for_a_bare_slash() {
        let mut app = app();
        typed(&mut app, "/");
        app.handle(Key::Tab);
        let popup = app.popup().unwrap();
        assert_eq!(popup.candidates().len(), commands::COMMANDS.len());
        assert_eq!(app.editor().text(), "/help", "the first command is applied");
    }

    #[test]
    fn tab_again_cycles_to_the_next_candidate() {
        let mut app = app();
        typed(&mut app, "/");
        app.handle(Key::Tab);
        assert_eq!(app.editor().text(), "/help");
        app.handle(Key::Tab);
        assert_eq!(app.editor().text(), "/new");
        assert_eq!(app.popup().unwrap().selected_index(), 1);
    }

    #[test]
    fn shift_tab_cycles_backwards() {
        let mut app = app();
        typed(&mut app, "/");
        app.handle(Key::Tab);
        app.handle(Key::Backtab);
        let last = commands::COMMANDS.last().unwrap().name;
        assert_eq!(app.editor().text(), format!("/{last}"));
    }

    #[test]
    fn cycling_wraps_back_to_the_first_candidate() {
        let mut app = app();
        typed(&mut app, "/");
        app.handle(Key::Tab);
        for _ in 0..commands::COMMANDS.len() {
            app.handle(Key::Tab);
        }
        assert_eq!(app.editor().text(), "/help");
    }

    #[test]
    fn the_popup_keeps_the_span_after_the_text_changed_length() {
        let mut app = app();
        typed(&mut app, "/");
        app.handle(Key::Tab);
        // `/help` is five characters; the second candidate must replace all of
        // them, not the one character that was typed.
        app.handle(Key::Tab);
        assert_eq!(app.editor().text(), "/new");
    }

    #[test]
    fn tab_on_plain_text_still_indents() {
        let mut app = app();
        typed(&mut app, "a");
        assert_eq!(app.handle(Key::Tab), Action::None);
        assert_eq!(app.editor().text(), "a  ");
        assert!(app.popup().is_none());
    }

    #[test]
    fn tab_with_no_match_explains_itself_and_keeps_the_draft() {
        let mut app = app();
        typed(&mut app, "/zzz");
        app.handle(Key::Tab);
        assert_eq!(app.editor().text(), "/zzz");
        assert!(app.popup().is_none());
        assert!(
            app.status().contains("no command matches"),
            "{}",
            app.status()
        );
    }

    #[test]
    fn completing_a_command_name_leaves_the_word_whole() {
        let mut app = app();
        app.set_world(world());
        typed(&mut app, "/mode");
        app.handle(Key::Tab);
        // No trailing space: the word the list completes stays the word the
        // cursor is in, so the next Tab keeps cycling the command names.
        assert_eq!(app.editor().text(), "/model");
        assert_eq!(app.popup().unwrap().kind(), completion::Kind::Command);
    }

    #[test]
    fn tab_completes_a_command_argument() {
        let mut app = app();
        app.set_world(world());
        typed(&mut app, "/model ");
        app.handle(Key::Tab);
        assert_eq!(app.editor().text(), "/model fast");
        assert_eq!(app.popup().unwrap().kind(), completion::Kind::Argument);
    }

    #[test]
    fn a_space_then_tab_takes_a_command_and_its_argument() {
        let mut app = app();
        app.set_world(world());
        typed(&mut app, "/mod");
        app.handle(Key::Tab);
        assert_eq!(app.editor().text(), "/model");
        app.handle(Key::Char(' '));
        app.handle(Key::Tab);
        assert_eq!(app.editor().text(), "/model fast");
    }

    #[test]
    fn tab_completes_a_file_reference_from_the_index() {
        let mut app = app();
        app.set_world(world());
        typed(&mut app, "look at @mai");
        app.handle(Key::Tab);
        assert_eq!(app.editor().text(), "look at @src/main.rs");
        assert_eq!(app.popup().unwrap().kind(), completion::Kind::File);
    }

    #[test]
    fn a_second_tab_cycles_between_two_files() {
        let mut app = app();
        app.set_world(world());
        typed(&mut app, "@");
        app.handle(Key::Tab);
        assert_eq!(app.editor().text(), "@src/main.rs");
        app.handle(Key::Tab);
        assert_eq!(app.editor().text(), "@src/model.rs");
    }

    #[test]
    fn typing_a_character_closes_the_popup() {
        let mut app = app();
        typed(&mut app, "/");
        app.handle(Key::Tab);
        assert!(app.popup().is_some());
        typed(&mut app, "x");
        assert!(app.popup().is_none());
    }

    #[test]
    fn escape_closes_the_popup_before_clearing_the_draft() {
        let mut app = app();
        typed(&mut app, "/hel");
        app.handle(Key::Tab);
        app.handle(Key::Escape);
        assert!(app.popup().is_none());
        assert_eq!(app.editor().text(), "/help");
        app.handle(Key::Escape);
        assert!(app.editor().is_empty());
    }

    #[test]
    fn arrow_keys_move_through_the_popup() {
        let mut app = app();
        typed(&mut app, "/");
        app.handle(Key::Tab);
        app.handle(Key::Down);
        assert_eq!(app.editor().text(), "/new");
        app.handle(Key::Up);
        assert_eq!(app.editor().text(), "/help");
    }

    #[test]
    fn enter_runs_a_command_instead_of_sending_it() {
        let mut app = app();
        typed(&mut app, "/tools");
        assert_eq!(
            app.handle(Key::Enter),
            Action::Command(Invocation {
                name: "tools".into(),
                argument: String::new(),
            })
        );
        assert!(app.editor().is_empty());
        assert!(!app.is_busy(), "a command is not a turn");
    }

    #[test]
    fn an_alias_runs_the_canonical_command() {
        let mut app = app();
        typed(&mut app, "/exit");
        assert_eq!(app.handle(Key::Enter), Action::Quit);
        assert!(app.should_quit());
    }

    #[test]
    fn a_command_argument_reaches_the_invocation() {
        let mut app = app();
        typed(&mut app, "/model deep");
        assert_eq!(
            app.handle(Key::Enter),
            Action::Command(Invocation {
                name: "model".into(),
                argument: "deep".into(),
            })
        );
    }

    #[test]
    fn help_is_answered_without_the_worker() {
        let mut app = app();
        typed(&mut app, "/help");
        assert_eq!(app.handle(Key::Enter), Action::None);
        assert!(matches!(
            app.transcript().entries().first(),
            Some(Entry::Report { title, .. }) if title == "commands"
        ));
    }

    #[test]
    fn a_bare_slash_lists_the_commands() {
        let mut app = app();
        typed(&mut app, "/");
        assert_eq!(app.handle(Key::Enter), Action::None);
        assert!(matches!(
            app.transcript().entries().first(),
            Some(Entry::Report { .. })
        ));
    }

    #[test]
    fn clear_empties_the_view_without_sending() {
        let mut app = app();
        app.apply(Update::Delta("earlier".into()));
        typed(&mut app, "/clear");
        assert_eq!(app.handle(Key::Enter), Action::None);
        assert!(app.transcript().entries().is_empty());
    }

    #[test]
    fn an_unknown_command_is_reported_without_starting_a_turn() {
        let mut app = app();
        typed(&mut app, "/nope");
        assert_eq!(app.handle(Key::Enter), Action::None);
        assert!(app.status().contains("unknown command"));
        assert!(!app.is_busy());
        assert!(app.transcript().entries().is_empty());
    }

    #[test]
    fn a_path_that_starts_with_a_slash_is_still_a_message() {
        let mut app = app();
        typed(&mut app, "/usr/local/bin is missing");
        assert_eq!(
            app.handle(Key::Enter),
            Action::Submit("/usr/local/bin is missing".into())
        );
        assert!(app.is_busy());
    }

    #[test]
    fn a_command_that_needs_the_worker_waits_for_the_turn_to_end() {
        let mut app = app();
        typed(&mut app, "hello");
        app.handle(Key::Enter);
        typed(&mut app, "/tools");
        assert_eq!(app.handle(Key::Enter), Action::None);
        assert!(app.status().contains("answers when this turn ends"));
        assert_eq!(app.editor().text(), "/tools", "the draft is kept");
    }

    #[test]
    fn help_still_works_while_a_turn_runs() {
        let mut app = app();
        typed(&mut app, "hello");
        app.handle(Key::Enter);
        typed(&mut app, "/help");
        assert_eq!(app.handle(Key::Enter), Action::None);
        assert!(app
            .transcript()
            .entries()
            .iter()
            .any(|entry| matches!(entry, Entry::Report { title, .. } if title == "commands")));
    }

    #[test]
    fn an_approval_request_dismisses_an_open_popup() {
        let mut app = app();
        typed(&mut app, "/");
        app.handle(Key::Tab);
        assert!(app.popup().is_some());
        app.apply(Update::ApprovalRequested {
            name: "write_file".into(),
        });
        assert!(app.popup().is_none());
    }

    #[test]
    fn a_command_with_nothing_to_complete_says_so_without_a_trailing_space() {
        let mut app = app();
        typed(&mut app, "/tools ");
        app.handle(Key::Tab);
        assert_eq!(app.status(), "this command has nothing to complete");
    }

    #[test]
    fn a_report_update_lands_as_one_block() {
        let mut app = app();
        app.apply(Update::Report(
            Report::info("tools").with_lines(vec!["  calc".into()]),
        ));
        assert!(matches!(
            app.transcript().entries()[0],
            Entry::Report { ref title, .. } if title == "tools"
        ));
    }

    #[test]
    fn a_world_update_replaces_the_header() {
        let mut app = app();
        app.set_world(world());
        app.apply(Update::World(World {
            model: "deep".into(),
            ..world()
        }));
        assert!(app.frame().header.contains("deep"));
    }

    #[test]
    fn a_reset_view_clears_the_transcript() {
        let mut app = app();
        app.apply(Update::Delta("old".into()));
        app.apply(Update::ResetView);
        assert!(app.transcript().entries().is_empty());
    }

    #[test]
    fn the_header_names_the_model_and_the_root() {
        let mut app = app();
        app.set_world(world());
        let header = app.frame().header;
        assert!(header.contains("fast"), "{header}");
        assert!(header.contains("project"), "{header}");
        assert!(header.starts_with('○'), "{header}");
    }

    #[test]
    fn the_header_marks_a_running_turn() {
        let mut app = app();
        app.set_world(world());
        typed(&mut app, "x");
        app.handle(Key::Enter);
        assert!(app.frame().header.starts_with('●'));
    }

    #[test]
    fn the_header_right_aligns_the_conversation_when_it_fits() {
        assert_eq!(
            compose_header("a", "b", 10),
            format!("a{}{}", " ".repeat(8), "b")
        );
    }

    #[test]
    fn the_header_drops_the_conversation_when_it_does_not_fit() {
        assert_eq!(compose_header("abcdef", "conversation", 8), "abcdef");
    }

    #[test]
    fn a_long_root_is_shortened_to_its_last_component() {
        assert_eq!(short_root("/home/user/work/project"), "project");
        assert_eq!(short_root("/"), "/");
    }

    #[test]
    fn drawing_places_the_popup_over_the_log() {
        let size = super::super::term::Size {
            columns: 40,
            rows: 12,
        };
        let mut app = App::new(40, size.transcript_rows());
        app.apply(Update::Delta("conversation".into()));
        typed(&mut app, "/");
        app.handle(Key::Tab);
        let frame = app.frame();
        assert!(!frame.panel.is_empty());
        let mut out = Vec::new();
        draw(&mut out, &frame, size).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("/help"), "{text}");
        // The popup is an overlay: it must not add a line to the screen.
        assert_eq!(text.matches("\r\n").count(), size.rows - 1, "{text:?}");
    }

    #[test]
    fn the_popup_never_covers_the_input_box() {
        let mut app = App::new(40, 5);
        typed(&mut app, "/");
        app.handle(Key::Tab);
        let frame = app.frame();
        assert!(frame.panel.len() >= 2, "{}", frame.panel.len());
        assert!(
            frame.panel.len() <= 3,
            "two rows of log stay visible: {}",
            frame.panel.len()
        );
    }

    #[test]
    fn a_tiny_terminal_still_completes_without_a_panel() {
        let mut app = App::new(40, 1);
        typed(&mut app, "/");
        app.handle(Key::Tab);
        assert_eq!(app.editor().text(), "/help");
        assert!(app.frame().panel.is_empty());
    }

    #[test]
    fn render_is_on_by_default() {
        assert!(app().is_rich());
    }

    #[test]
    fn the_render_command_toggles_the_mode() {
        let mut app = app();
        typed(&mut app, "/render");
        app.handle(Key::Enter);
        assert!(!app.is_rich(), "the first use turns rich rendering off");
        assert!(app.editor().is_empty());
        typed(&mut app, "/render");
        app.handle(Key::Enter);
        assert!(app.is_rich(), "the second use turns it back on");
    }

    #[test]
    fn the_render_command_takes_an_explicit_state() {
        let mut app = app();
        typed(&mut app, "/render off");
        app.handle(Key::Enter);
        assert!(!app.is_rich());
        typed(&mut app, "/render on");
        app.handle(Key::Enter);
        assert!(app.is_rich());
    }

    #[test]
    fn a_render_argument_that_is_not_a_state_keeps_the_draft() {
        let mut app = app();
        typed(&mut app, "/render maybe");
        app.handle(Key::Enter);
        assert!(app.is_rich(), "nothing changed");
        assert_eq!(app.editor().text(), "/render maybe");
        assert!(app.status().contains("on or off"));
    }

    #[test]
    fn the_render_command_answers_while_a_turn_runs() {
        let mut app = app();
        typed(&mut app, "hello");
        app.handle(Key::Enter);
        assert!(app.is_busy());
        typed(&mut app, "/render off");
        app.handle(Key::Enter);
        assert!(!app.is_rich(), "a view setting is not a session change");
    }

    #[test]
    fn plain_rendering_leaves_the_answer_unstyled() {
        let mut app = app();
        app.set_rich(false);
        app.apply(Update::Delta("a **bold** word".into()));
        let frame = app.frame();
        assert!(frame
            .lines
            .iter()
            .all(|line| line.spans.iter().all(|span| span.attr.is_none())));
        assert!(frame
            .lines
            .iter()
            .any(|line| line.text().contains("**bold**")));
    }

    #[test]
    fn rich_rendering_draws_the_answer_as_markdown() {
        let mut app = app();
        app.apply(Update::Delta("a **bold** word".into()));
        let frame = app.frame();
        assert!(frame
            .lines
            .iter()
            .any(|line| line.text() == "a bold word"));
        assert!(frame
            .lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .any(|span| span.attr.bold));
    }
}

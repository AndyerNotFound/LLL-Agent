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

use super::editor::Editor;
use super::key::Key;
use super::transcript::{Entry, Transcript};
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
        }
    }

    /// Apply a new terminal size.
    ///
    /// The scroll offset is clamped again because a narrower terminal wraps into
    /// more lines, and an offset that was valid at the old width can point past
    /// the top.
    pub fn resize(&mut self, width: usize, height: usize) {
        self.width = width.max(1);
        self.height = height;
        let (_, max_offset) = self.transcript.viewport(self.width, self.height);
        self.transcript.scroll_up(0, max_offset);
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
                let (_, max_offset) = self.transcript.viewport(self.width, self.height);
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
            Key::Tab => {
                self.editor.insert_str("  ");
                Action::None
            }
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
            }
            Update::ToolFinished {
                name,
                output,
                is_error,
            } => {
                self.transcript.finish_tool(&name, &output, is_error);
            }
            Update::Notice(text) => self.transcript.push(Entry::Notice(text)),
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
        let (lines, _) = self.transcript.viewport(self.width, self.height);
        let input_width = self.width.saturating_sub(2).max(1);
        let text = self.editor.text();
        let input_lines = wrap::wrap(&text, input_width);
        // The cursor is placed by its position in the *wrapped* text, not by
        // counting newlines: the box soft-wraps, so a long line occupies several
        // visual rows and a newline count would put the cursor on the wrong one.
        let (cursor_line, cursor_column) =
            visual_cursor(&text, self.editor.byte_offset(), input_width);
        Frame {
            lines,
            input: input_lines,
            cursor_line,
            cursor_column,
            status: self.status.clone(),
            pending: self.pending_approval.clone(),
            following: self.transcript.is_following(),
        }
    }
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
    pub lines: Vec<super::transcript::Line>,
    pub input: Vec<String>,
    pub cursor_line: usize,
    pub cursor_column: usize,
    pub status: String,
    pub pending: Option<String>,
    pub following: bool,
}

/// Draw one frame.
///
/// The whole screen is redrawn rather than diffed. A terminal repaint of a few
/// thousand characters is far cheaper than the bookkeeping needed to know which
/// cells changed, and the input line moves the cursor anyway.
pub fn draw<W: std::io::Write>(
    out: &mut W,
    frame: &Frame,
    size: super::term::Size,
) -> std::io::Result<()> {
    use super::term::{style_codes, VISIBLE_INPUT_LINES};

    out.write_all(b"\x1b[H")?;
    for row in 0..size.transcript_rows() {
        out.write_all(b"\x1b[2K")?;
        if let Some(line) = frame.lines.get(row) {
            let (prefix, suffix) = style_codes(line.style);
            if !prefix.is_empty() {
                out.write_all(prefix.as_bytes())?;
            }
            out.write_all(line.text.as_bytes())?;
            if !suffix.is_empty() {
                out.write_all(suffix.as_bytes())?;
            }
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
            out.write_all(line.as_bytes())?;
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

    // Put the cursor back inside the box. The row is clamped to the visible
    // slice so a long draft cannot move the cursor onto the status line or past
    // the bottom of the screen.
    let cursor_row = frame.cursor_line.saturating_sub(first_visible);
    let row = size.transcript_rows() + 1 + cursor_row.min(VISIBLE_INPUT_LINES - 1);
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
        assert_eq!(app.handle(Key::Enter), Action::Submit("hello".into()));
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
        for index in 0..30 {
            app.apply(Update::Delta(format!("line {index}\n")));
        }
        let (_, max_offset) = app.transcript().viewport(40, 20);
        app.transcript_mut().scroll_up(1000, max_offset);
        assert!(app.transcript().scroll() > 0);
        app.resize(40, 100);
        let (_, new_max) = app.transcript().viewport(40, 100);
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
        assert_eq!(frame.input, vec!["abc"]);
    }

    #[test]
    fn the_frame_wraps_a_long_input_and_tracks_the_cursor_line() {
        let mut app = App::new(10, 6);
        typed(&mut app, "abcdefghijkl");
        let frame = app.frame();
        assert!(frame.input.len() > 1, "{:?}", frame.input);
        // Twelve characters in a ten-column box: eight fit, four wrap.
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
            .any(|line| line.style == Style::Assistant && line.text == "theirs"));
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
}

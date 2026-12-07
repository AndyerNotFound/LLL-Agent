//! The conversation view: entries, layout and scrolling.
//!
//! Pure. It takes a width and produces the lines a terminal should draw, so the
//! whole of "what does the user see" is testable without a terminal.
//!
//! # Why the layout is recomputed instead of cached
//!
//! A terminal resize changes every wrapped line, and a cached layout would have
//! to be invalidated on resize, on every streaming delta and on every entry
//! append. Recomputing is O(characters on screen), which is a few thousand
//! characters — cheaper than the bookkeeping and impossible to get stale.
//!
//! # Scrolling
//!
//! The offset counts lines up from the bottom, because that is how a chat log is
//! read: zero means "show the newest line". While the user is at the bottom a
//! new delta keeps them there; once they scroll up the view stays put, so
//! reading history is not interrupted by the model still talking.

use super::wrap;

/// How a line is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// The user's own message.
    User,
    /// Assistant prose.
    Assistant,
    /// Assistant reasoning, drawn dimmed.
    Reasoning,
    /// A tool call line: name, arguments, outcome.
    Tool,
    /// Tool output, indented and dimmed.
    ToolOutput,
    /// A status or system notice.
    Notice,
    /// A failure.
    Error,
    /// The title bar above the transcript.
    Header,
    /// A body row of the completion popup.
    Panel,
    /// The selected row of the completion popup.
    PanelSelected,
    /// The popup's own header.
    PanelTitle,
    /// The title of a `/command` report.
    ReportTitle,
    /// A body line of a `/command` report.
    ReportBody,
}

/// One styled line ready to draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub style: Style,
    pub text: String,
}

/// One conversation entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    User(String),
    Assistant(String),
    Reasoning(String),
    Tool(ToolEntry),
    Notice(String),
    Error(String),
    /// The answer to a `/command`: one title and its body, kept together so a
    /// long report scrolls as a block rather than as unrelated notices.
    Report {
        title: String,
        lines: Vec<String>,
        failed: bool,
    },
}

/// A tool call and, once it has run, its result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolEntry {
    pub name: String,
    /// The model's arguments, already compacted to one line.
    pub arguments: String,
    pub state: ToolState,
    pub output: String,
    pub is_error: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolState {
    /// Waiting for the user to allow or refuse it.
    PendingApproval,
    /// Running now.
    Running,
    /// Finished, successfully or not.
    Done,
    /// Refused by the user.
    Denied,
}

impl ToolState {
    fn marker(self, is_error: bool) -> &'static str {
        match self {
            Self::PendingApproval => "?",
            Self::Running => "…",
            Self::Done if is_error => "✗",
            Self::Done => "✓",
            Self::Denied => "⊘",
        }
    }
}

/// Longest tool output shown before it is cut.
///
/// A tool result can be a whole file. Showing all of it would push the
/// conversation off the screen, so the view shows the head and says how much was
/// withheld. The full text is still in the transcript the model sees.
const MAX_TOOL_OUTPUT_LINES: usize = 12;

/// The whole conversation, in order.
#[derive(Clone, Debug, Default)]
pub struct Transcript {
    entries: Vec<Entry>,
    /// Lines scrolled up from the bottom. Zero follows new output.
    scroll: usize,
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn scroll(&self) -> usize {
        self.scroll
    }

    /// Whether the view is following new output.
    pub fn is_following(&self) -> bool {
        self.scroll == 0
    }

    pub fn push(&mut self, entry: Entry) {
        self.entries.push(entry);
    }

    /// Append text to the last assistant entry, or start one.
    ///
    /// Streaming arrives one delta at a time; each delta must extend the same
    /// entry rather than creating a new one per token.
    pub fn push_assistant_delta(&mut self, text: &str) {
        match self.entries.last_mut() {
            Some(Entry::Assistant(existing)) => existing.push_str(text),
            _ => self.entries.push(Entry::Assistant(text.to_owned())),
        }
    }

    /// Append reasoning text, or start a reasoning entry.
    pub fn push_reasoning_delta(&mut self, text: &str) {
        match self.entries.last_mut() {
            Some(Entry::Reasoning(existing)) => existing.push_str(text),
            _ => self.entries.push(Entry::Reasoning(text.to_owned())),
        }
    }

    /// Start a tool call that is waiting for a decision.
    pub fn start_tool(&mut self, name: &str, arguments: &str) -> usize {
        self.entries.push(Entry::Tool(ToolEntry {
            name: name.to_owned(),
            arguments: compact_arguments(arguments),
            state: ToolState::Running,
            output: String::new(),
            is_error: false,
        }));
        self.entries.len() - 1
    }

    /// Update the newest tool call with the given name, creating it if needed.
    ///
    /// A host that does not stream tool-start events still reports results, and
    /// a result the interface silently dropped would leave the user looking at a
    /// model that answers from a tool they never saw run. Creating the entry here
    /// is what makes the view truthful in both cases.
    ///
    /// Returns whether an existing entry was updated.
    pub fn finish_tool(&mut self, name: &str, output: &str, is_error: bool) -> bool {
        let found = self.entries.iter_mut().rev().find_map(|entry| match entry {
            Entry::Tool(tool) if tool.name == name => Some(tool),
            _ => None,
        });
        match found {
            Some(tool) => {
                tool.state = ToolState::Done;
                tool.output = output.to_owned();
                tool.is_error = is_error;
                true
            }
            None => {
                self.entries.push(Entry::Tool(ToolEntry {
                    name: name.to_owned(),
                    arguments: String::new(),
                    state: ToolState::Done,
                    output: output.to_owned(),
                    is_error,
                }));
                false
            }
        }
    }

    /// Mark the newest open call of this name as waiting for approval.
    ///
    /// Creates the entry when the host has not reported a start, for the same
    /// reason as [`Transcript::finish_tool`].
    pub fn request_approval(&mut self, name: &str) -> bool {
        let found = self.entries.iter_mut().rev().find_map(|entry| match entry {
            Entry::Tool(tool) if tool.name == name => Some(tool),
            _ => None,
        });
        match found {
            Some(tool) => {
                tool.state = ToolState::PendingApproval;
                true
            }
            None => {
                self.entries.push(Entry::Tool(ToolEntry {
                    name: name.to_owned(),
                    arguments: String::new(),
                    state: ToolState::PendingApproval,
                    output: String::new(),
                    is_error: false,
                }));
                false
            }
        }
    }

    /// Record the user's decision on the newest pending call.
    pub fn resolve_approval(&mut self, name: &str, approved: bool) -> bool {
        let Some(Entry::Tool(tool)) = self
            .entries
            .iter_mut()
            .rev()
            .find(|entry| matches!(entry, Entry::Tool(tool) if tool.name == name))
        else {
            return false;
        };
        if tool.state != ToolState::PendingApproval {
            return false;
        }
        tool.state = if approved {
            ToolState::Running
        } else {
            ToolState::Denied
        };
        true
    }

    /// Scroll up by `lines`, clamped so the view cannot go past the top.
    ///
    /// The clamp needs the rendered height, which depends on the width, so the
    /// caller passes it. Without it a scroll could leave a blank screen that the
    /// user cannot tell apart from a hung program.
    pub fn scroll_up(&mut self, lines: usize, max_offset: usize) {
        self.scroll = (self.scroll + lines).min(max_offset);
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll = self.scroll.saturating_sub(lines);
    }

    /// Jump to the newest line and resume following.
    pub fn scroll_to_bottom(&mut self) {
        self.scroll = 0;
    }

    /// Render every entry at this width, unfiltered by the viewport.
    pub fn render(&self, width: usize) -> Vec<Line> {
        let mut lines = Vec::new();
        for entry in &self.entries {
            render_entry(entry, width, &mut lines);
        }
        lines
    }

    /// Render the `height` lines ending at the current scroll position.
    ///
    /// Returns the visible window and the maximum scroll offset for this width
    /// and height, so the caller can clamp the next scroll without re-rendering.
    pub fn viewport(&self, width: usize, height: usize) -> (Vec<Line>, usize) {
        let all = self.render(width);
        if height == 0 {
            return (Vec::new(), 0);
        }
        let max_offset = all.len().saturating_sub(height);
        let scroll = self.scroll.min(max_offset);
        let end = all.len() - scroll;
        let start = end.saturating_sub(height);
        (all[start..end].to_vec(), max_offset)
    }
}

fn render_entry(entry: &Entry, width: usize, lines: &mut Vec<Line>) {
    match entry {
        Entry::User(text) => {
            let gutter = "› ";
            for (index, line) in wrap::wrap(text, width.saturating_sub(2))
                .into_iter()
                .enumerate()
            {
                lines.push(Line {
                    style: Style::User,
                    text: if index == 0 {
                        format!("{gutter}{line}")
                    } else {
                        format!("  {line}")
                    },
                });
            }
            lines.push(blank());
        }
        Entry::Assistant(text) => {
            for line in wrap::wrap(text, width) {
                lines.push(Line {
                    style: Style::Assistant,
                    text: line,
                });
            }
            lines.push(blank());
        }
        Entry::Reasoning(text) => {
            for line in wrap::wrap(text, width.saturating_sub(2)) {
                lines.push(Line {
                    style: Style::Reasoning,
                    text: format!("  {line}"),
                });
            }
            lines.push(blank());
        }
        Entry::Notice(text) => {
            for line in wrap::wrap(text, width.saturating_sub(2)) {
                lines.push(Line {
                    style: Style::Notice,
                    text: format!("  {line}"),
                });
            }
        }
        Entry::Error(text) => {
            for line in wrap::wrap(text, width.saturating_sub(2)) {
                lines.push(Line {
                    style: Style::Error,
                    text: format!("! {line}"),
                });
            }
        }
        Entry::Report {
            title,
            lines: body,
            failed,
        } => {
            lines.push(Line {
                style: if *failed {
                    Style::Error
                } else {
                    Style::ReportTitle
                },
                text: wrap::truncate(title, width),
            });
            for line in body {
                // A report is usually a table, and `wrap` collapses runs of
                // spaces, which would destroy the columns. Short rows are drawn
                // as written; only a row that does not fit is wrapped.
                let indented = format!("  {line}");
                if wrap::width(&indented) <= width {
                    lines.push(Line {
                        style: Style::ReportBody,
                        text: indented,
                    });
                    continue;
                }
                for wrapped in wrap::wrap(line, width.saturating_sub(2)) {
                    lines.push(Line {
                        style: Style::ReportBody,
                        text: format!("  {wrapped}"),
                    });
                }
            }
            lines.push(blank());
        }
        Entry::Tool(tool) => render_tool(tool, width, lines),
    }
}

fn render_tool(tool: &ToolEntry, width: usize, lines: &mut Vec<Line>) {
    let header = format!(
        "{} {}{}",
        tool.state.marker(tool.is_error),
        tool.name,
        if tool.arguments.is_empty() {
            String::new()
        } else {
            format!("({})", tool.arguments)
        }
    );
    for (index, line) in wrap::wrap(&header, width.saturating_sub(2))
        .into_iter()
        .enumerate()
    {
        lines.push(Line {
            style: Style::Tool,
            text: if index == 0 {
                format!("  {line}")
            } else {
                format!("    {line}")
            },
        });
    }

    // A pending or running call has no output yet; showing an empty body would
    // look like a failed call.
    if tool.state == ToolState::PendingApproval {
        lines.push(Line {
            style: Style::Notice,
            text: "    waiting for your decision".into(),
        });
    }
    if tool.output.is_empty() {
        return;
    }
    let output_lines: Vec<&str> = tool.output.lines().collect();
    let shown = output_lines.len().min(MAX_TOOL_OUTPUT_LINES);
    for line in &output_lines[..shown] {
        for wrapped in wrap::wrap(line, width.saturating_sub(6)) {
            lines.push(Line {
                style: Style::ToolOutput,
                text: format!("    {wrapped}"),
            });
        }
    }
    if output_lines.len() > shown {
        lines.push(Line {
            style: Style::Notice,
            text: format!(
                "    … {} more line{}",
                output_lines.len() - shown,
                if output_lines.len() - shown == 1 {
                    ""
                } else {
                    "s"
                }
            ),
        });
    }
}

fn blank() -> Line {
    Line {
        style: Style::Assistant,
        text: String::new(),
    }
}

/// Squash tool arguments onto one short line.
///
/// The model writes JSON, often pretty-printed. A tool header is a label, not a
/// document, so newlines become spaces and a long body is cut. The full
/// arguments remain available in the message the model sees.
fn compact_arguments(arguments: &str) -> String {
    let squashed = arguments.split_whitespace().collect::<Vec<_>>().join(" ");
    wrap::truncate(&squashed, 80)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|line| line.text.clone()).collect()
    }

    #[test]
    fn an_empty_transcript_renders_nothing() {
        assert!(Transcript::new().render(40).is_empty());
    }

    #[test]
    fn a_user_message_is_marked_and_indented() {
        let mut transcript = Transcript::new();
        transcript.push(Entry::User("hello".into()));
        let lines = transcript.render(40);
        assert_eq!(lines[0].text, "› hello");
        assert_eq!(lines[0].style, Style::User);
    }

    #[test]
    fn a_long_user_message_wraps_under_its_marker() {
        let mut transcript = Transcript::new();
        transcript.push(Entry::User("one two three four".into()));
        let lines = transcript.render(10);
        assert_eq!(lines[0].text, "› one two");
        assert_eq!(lines[1].text, "  three");
    }

    #[test]
    fn assistant_deltas_extend_one_entry() {
        let mut transcript = Transcript::new();
        transcript.push_assistant_delta("hel");
        transcript.push_assistant_delta("lo");
        assert_eq!(transcript.entries().len(), 1);
        assert_eq!(transcript.entries()[0], Entry::Assistant("hello".into()));
    }

    #[test]
    fn a_delta_after_a_user_message_starts_a_new_entry() {
        let mut transcript = Transcript::new();
        transcript.push(Entry::User("hi".into()));
        transcript.push_assistant_delta("hello");
        assert_eq!(transcript.entries().len(), 2);
    }

    #[test]
    fn reasoning_deltas_are_their_own_entry() {
        let mut transcript = Transcript::new();
        transcript.push_reasoning_delta("thinking");
        transcript.push_reasoning_delta(" harder");
        assert_eq!(
            transcript.entries()[0],
            Entry::Reasoning("thinking harder".into())
        );
    }

    #[test]
    fn a_tool_call_shows_its_marker_and_arguments() {
        let mut transcript = Transcript::new();
        transcript.start_tool("read_file", "{\"path\":\"/a\"}");
        let lines = transcript.render(60);
        assert!(lines[0].text.contains('…'), "{:?}", lines[0]);
        assert!(lines[0].text.contains("read_file"), "{:?}", lines[0]);
        assert!(lines[0].text.contains("/a"), "{:?}", lines[0]);
    }

    #[test]
    fn a_finished_tool_shows_a_check_and_its_output() {
        let mut transcript = Transcript::new();
        transcript.start_tool("read_file", "{}");
        assert!(transcript.finish_tool("read_file", "line one\nline two", false));
        let lines = transcript.render(60);
        assert!(lines[0].text.contains('✓'), "{:?}", lines[0]);
        assert!(lines.iter().any(|line| line.text.contains("line one")));
    }

    #[test]
    fn a_failed_tool_shows_a_cross() {
        let mut transcript = Transcript::new();
        transcript.start_tool("run_command", "{}");
        transcript.finish_tool("run_command", "boom", true);
        let lines = transcript.render(60);
        assert!(lines[0].text.contains('✗'), "{:?}", lines[0]);
        assert!(lines[0].style == Style::Tool);
    }

    #[test]
    fn a_pending_tool_says_it_is_waiting() {
        let mut transcript = Transcript::new();
        transcript.start_tool("write_file", "{}");
        assert!(transcript.request_approval("write_file"));
        let lines = transcript.render(60);
        assert!(lines[0].text.contains('?'), "{:?}", lines[0]);
        assert!(
            lines.iter().any(|line| line.text.contains("waiting")),
            "{lines:?}"
        );
    }

    #[test]
    fn a_denied_tool_is_marked_and_not_running() {
        let mut transcript = Transcript::new();
        transcript.start_tool("write_file", "{}");
        transcript.request_approval("write_file");
        assert!(transcript.resolve_approval("write_file", false));
        let lines = transcript.render(60);
        assert!(lines[0].text.contains('⊘'), "{:?}", lines[0]);
    }

    #[test]
    fn approving_a_pending_tool_returns_it_to_running() {
        let mut transcript = Transcript::new();
        transcript.start_tool("write_file", "{}");
        transcript.request_approval("write_file");
        assert!(transcript.resolve_approval("write_file", true));
        let lines = transcript.render(60);
        assert!(lines[0].text.contains('…'), "{:?}", lines[0]);
    }

    #[test]
    fn resolving_a_tool_that_is_not_pending_is_refused() {
        let mut transcript = Transcript::new();
        transcript.start_tool("write_file", "{}");
        assert!(!transcript.resolve_approval("write_file", true));
    }

    #[test]
    fn a_result_for_an_unreported_tool_still_appears() {
        let mut transcript = Transcript::new();
        assert!(!transcript.finish_tool("read_file", "content", false));
        assert_eq!(
            transcript.entries(),
            &[Entry::Tool(ToolEntry {
                name: "read_file".into(),
                arguments: String::new(),
                state: ToolState::Done,
                output: "content".into(),
                is_error: false,
            })]
        );
    }

    #[test]
    fn an_approval_for_an_unreported_tool_still_appears() {
        let mut transcript = Transcript::new();
        assert!(!transcript.request_approval("write_file"));
        let lines = transcript.render(60);
        assert!(lines[0].text.contains('?'), "{:?}", lines[0]);
        assert!(
            lines.iter().any(|line| line.text.contains("waiting")),
            "{lines:?}"
        );
    }

    #[test]
    fn a_very_long_tool_output_is_cut_with_a_count() {
        let mut transcript = Transcript::new();
        transcript.start_tool("read_file", "{}");
        let output = (0..20)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        transcript.finish_tool("read_file", &output, false);
        let lines = transcript.render(60);
        let body = lines
            .iter()
            .filter(|line| line.style == Style::ToolOutput)
            .count();
        assert_eq!(body, MAX_TOOL_OUTPUT_LINES);
        assert!(
            lines.iter().any(|line| line.text.contains("8 more lines")),
            "{lines:?}"
        );
    }

    #[test]
    fn a_notice_and_an_error_are_visually_distinct() {
        let mut transcript = Transcript::new();
        transcript.push(Entry::Notice("heads up".into()));
        transcript.push(Entry::Error("it broke".into()));
        let lines = transcript.render(40);
        assert_eq!(lines[0].style, Style::Notice);
        assert_eq!(lines[1].text, "! it broke");
        assert_eq!(lines[1].style, Style::Error);
    }

    #[test]
    fn the_viewport_shows_the_newest_lines_by_default() {
        let mut transcript = Transcript::new();
        for index in 0..10 {
            transcript.push(Entry::Assistant(format!("line {index}")));
        }
        let (visible, max_offset) = transcript.viewport(40, 3);
        assert_eq!(visible.len(), 3);
        assert!(visible.last().unwrap().text.is_empty());
        assert!(max_offset > 0);
    }

    #[test]
    fn scrolling_up_moves_the_window_backwards() {
        let mut transcript = Transcript::new();
        for index in 0..10 {
            transcript.push(Entry::Assistant(format!("line {index}")));
        }
        let (bottom, max_offset) = transcript.viewport(40, 3);
        transcript.scroll_up(4, max_offset);
        let (scrolled, _) = transcript.viewport(40, 3);
        assert_ne!(text_of(&bottom), text_of(&scrolled));
        assert!(!transcript.is_following());
    }

    #[test]
    fn scrolling_is_clamped_to_the_available_height() {
        let mut transcript = Transcript::new();
        transcript.push(Entry::Assistant("only one".into()));
        let (_, max_offset) = transcript.viewport(40, 10);
        assert_eq!(max_offset, 0);
        transcript.scroll_up(100, max_offset);
        assert_eq!(transcript.scroll(), 0);
    }

    #[test]
    fn scrolling_back_to_the_bottom_resumes_following() {
        let mut transcript = Transcript::new();
        for index in 0..10 {
            transcript.push(Entry::Assistant(format!("line {index}")));
        }
        let (_, max_offset) = transcript.viewport(40, 3);
        transcript.scroll_up(5, max_offset);
        transcript.scroll_to_bottom();
        assert!(transcript.is_following());
    }

    #[test]
    fn scrolling_down_stops_at_the_bottom() {
        let mut transcript = Transcript::new();
        for index in 0..10 {
            transcript.push(Entry::Assistant(format!("line {index}")));
        }
        let (_, max_offset) = transcript.viewport(40, 3);
        transcript.scroll_up(2, max_offset);
        transcript.scroll_down(99);
        assert_eq!(transcript.scroll(), 0);
    }

    #[test]
    fn a_zero_height_viewport_shows_nothing() {
        let mut transcript = Transcript::new();
        transcript.push(Entry::Assistant("x".into()));
        let (visible, max_offset) = transcript.viewport(40, 0);
        assert!(visible.is_empty());
        assert_eq!(max_offset, 0);
    }

    #[test]
    fn tool_arguments_are_squashed_onto_one_line() {
        assert_eq!(
            compact_arguments("{\n  \"path\": \"/a\"\n}"),
            "{ \"path\": \"/a\" }"
        );
    }

    #[test]
    fn very_long_tool_arguments_are_truncated() {
        let long = "x".repeat(200);
        assert!(wrap::width(&compact_arguments(&long)) <= 80);
    }

    #[test]
    fn a_report_renders_a_title_and_an_indented_body() {
        let mut transcript = Transcript::new();
        transcript.push(Entry::Report {
            title: "tools".into(),
            lines: vec!["  calc".into()],
            failed: false,
        });
        let lines = transcript.render(40);
        assert_eq!(lines[0].text, "tools");
        assert_eq!(lines[0].style, Style::ReportTitle);
        assert_eq!(lines[1].text, "    calc");
        assert_eq!(lines[1].style, Style::ReportBody);
    }

    #[test]
    fn a_failed_report_is_drawn_as_an_error() {
        let mut transcript = Transcript::new();
        transcript.push(Entry::Report {
            title: "no route named fast".into(),
            lines: Vec::new(),
            failed: true,
        });
        assert_eq!(transcript.render(40)[0].style, Style::Error);
    }

    #[test]
    fn a_report_body_wraps_inside_the_width() {
        let mut transcript = Transcript::new();
        transcript.push(Entry::Report {
            title: "settings".into(),
            lines: vec!["a line long enough to need wrapping".into()],
            failed: false,
        });
        for line in transcript.render(12) {
            assert!(wrap::width(&line.text) <= 12, "{line:?}");
        }
    }

    #[test]
    fn a_report_ends_with_a_blank_line() {
        let mut transcript = Transcript::new();
        transcript.push(Entry::Report {
            title: "tools".into(),
            lines: vec!["  calc".into()],
            failed: false,
        });
        let lines = transcript.render(40);
        assert!(lines.last().unwrap().text.is_empty());
    }

    #[test]
    fn an_entry_with_a_newline_renders_as_several_lines() {
        let mut transcript = Transcript::new();
        transcript.push(Entry::Assistant("a\nb".into()));
        let lines = transcript.render(40);
        assert_eq!(lines[0].text, "a");
        assert_eq!(lines[1].text, "b");
    }
}

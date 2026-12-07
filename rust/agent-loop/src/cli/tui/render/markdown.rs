//! Markdown to styled lines.
//!
//! `pulldown-cmark` is a pull parser: it hands over a flat stream of events and
//! this module turns that stream into lines a terminal can draw. The shape of
//! the code follows the shape of the stream — one method per event kind, and a
//! small amount of state for what cannot be decided until a block closes.
//!
//! # What a line is
//!
//! Every emitted line is a structural prefix (quote markers, list indents) plus
//! the content that wrapped into it. Wrapping happens *after* the prefix is
//! known, so a nested list inside a quote wraps at the right column instead of
//! overflowing and corrupting the screen below it.
//!
//! # The layout contract
//!
//! No line this module emits is wider than the width it was given. That is the
//! one invariant the alternate screen depends on: one row too wide and the
//! terminal wraps it, which shifts every row below and leaves the top of the log
//! unreachable. Every path that builds a line therefore goes through
//! [`Renderer::emit`], which cuts anything longer.
//!
//! # Reasoning is the same renderer
//!
//! [`Mode::Reasoning`] wraps the whole document in a quote, drops every colour
//! and draws it in the dimmed italic line style. One renderer, two modes: a
//! reasoning block that rendered differently from prose would be a second set of
//! rules to keep in step with the first.

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use super::super::wrap;
use super::attr::{Attr, Color, Style};
use super::highlight;
use super::span::{spans_width, truncate_spans, wrap_spans, wrap_verbatim, Line, Span};

/// How a document is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Assistant prose.
    Prose,
    /// Reasoning: quoted, dimmed, italic, and stripped of colour.
    Reasoning,
}

/// The extensions this renderer understands.
///
/// Footnotes, definition lists, heading attributes, metadata blocks and
/// wikilinks are deliberately off: each would need a shape of its own on a
/// terminal that has no way to show them, and wikilinks in particular have a
/// history of pathological parse times. Smart punctuation is off because it
/// rewrites the model's characters.
fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH
}

fn code_attr() -> Attr {
    Attr::color(Color::Cyan)
}

fn math_attr() -> Attr {
    Attr::dim().merge(Attr::italic())
}

fn link_attr() -> Attr {
    Attr::color(Color::Blue).merge(Attr::underline())
}

fn url_attr() -> Attr {
    Attr::dim()
}

fn quote_attr() -> Attr {
    Attr::dim()
}

fn marker_attr() -> Attr {
    Attr::dim()
}

fn rule_attr() -> Attr {
    Attr::dim()
}

fn html_attr() -> Attr {
    Attr::dim()
}

fn task_done_attr() -> Attr {
    Attr::color(Color::Green)
}

fn heading_attr(level: HeadingLevel) -> Attr {
    match level {
        // One level of hierarchy is enough on a terminal: the top heading is
        // underlined, the rest are simply bold.
        HeadingLevel::H1 => Attr::bold().merge(Attr::underline()),
        _ => Attr::bold(),
    }
}

/// The grammar named by a fence, if any.
fn fence_token(kind: &CodeBlockKind<'_>) -> Option<String> {
    match kind {
        CodeBlockKind::Fenced(info) => {
            let info = info.split_whitespace().next().unwrap_or("");
            if info.is_empty() {
                None
            } else {
                Some(info.to_owned())
            }
        }
        CodeBlockKind::Indented => None,
    }
}

/// One level of list nesting.
struct ListState {
    ordered: bool,
    next: u64,
}

/// A table being collected, because its column widths are only known once every
/// row has arrived.
struct Table {
    alignments: Vec<Alignment>,
    head: Vec<Vec<Span>>,
    rows: Vec<Vec<Vec<Span>>>,
    row: Vec<Vec<Span>>,
}

impl Table {
    fn new(alignments: Vec<Alignment>) -> Self {
        Self {
            alignments,
            head: Vec::new(),
            rows: Vec::new(),
            row: Vec::new(),
        }
    }
}

/// A fenced block being collected, because a highlighter needs the whole text.
struct CodeBlock {
    token: Option<String>,
    text: String,
}

struct Renderer {
    width: usize,
    style: Style,
    /// Whether span colours survive. Reasoning drops them: the point of a
    /// reasoning block is that it reads as an aside.
    keep_colors: bool,
    out: Vec<Line>,
    /// The structural prefix every line carries: quote markers and list indents.
    prefix: Vec<Span>,
    /// Where each frame's prefix began, so a frame can be popped exactly.
    frames: Vec<usize>,
    /// The marker for the first line of the block being built.
    first: Vec<Span>,
    /// Columns the marker occupies, which every continuation line is padded to.
    hang: usize,
    /// The hanging indent each open list was started under, so closing a nested
    /// list puts the outer item's indent back.
    hangs: Vec<usize>,
    /// Whether the next flush still owes the marker.
    marker_pending: bool,
    /// Inline content of the block being built.
    buffer: Vec<Span>,
    /// Inline attributes currently open.
    inline: Vec<Attr>,
    /// Open links and images: the destination and where its text began.
    links: Vec<(String, usize)>,
    lists: Vec<ListState>,
    /// Whether a blank line is owed before the next block.
    want_blank: bool,
    /// Whether the current item contained a paragraph, which is what makes a
    /// list loose and its items separated by a blank line.
    item_had_paragraph: bool,
    code: Option<CodeBlock>,
    table: Option<Table>,
}

impl Renderer {
    fn new(width: usize, mode: Mode) -> Self {
        let (style, keep_colors) = match mode {
            Mode::Prose => (Style::Assistant, true),
            Mode::Reasoning => (Style::Reasoning, false),
        };
        let mut renderer = Self {
            width,
            style,
            keep_colors,
            out: Vec::new(),
            prefix: Vec::new(),
            frames: Vec::new(),
            first: Vec::new(),
            hang: 0,
            hangs: Vec::new(),
            marker_pending: false,
            buffer: Vec::new(),
            inline: Vec::new(),
            links: Vec::new(),
            lists: Vec::new(),
            want_blank: false,
            item_had_paragraph: false,
            code: None,
            table: None,
        };
        if mode == Mode::Reasoning {
            renderer.push_prefix(vec![Span::new("> ", quote_attr())]);
        }
        renderer
    }

    /// The attributes the open inline tags add up to.
    fn current_attr(&self) -> Attr {
        let mut attr = Attr::NONE;
        for layer in &self.inline {
            attr = attr.merge(*layer);
        }
        attr
    }

    fn restyle(&self, attr: Attr) -> Attr {
        if self.keep_colors {
            attr
        } else {
            Attr {
                color: None,
                ..attr
            }
        }
    }

    /// Append inline text to the block being built.
    fn push_text(&mut self, text: &str, attr: Attr) {
        if text.is_empty() {
            return;
        }
        let attr = self.restyle(self.current_attr().merge(attr));
        if let Some(last) = self.buffer.last_mut() {
            if last.attr == attr {
                last.text.push_str(text);
                return;
            }
        }
        self.buffer.push(Span::new(text, attr));
    }

    fn push_prefix(&mut self, spans: Vec<Span>) {
        self.frames.push(self.prefix.len());
        self.prefix.extend(spans);
    }

    fn pop_prefix(&mut self) {
        if let Some(length) = self.frames.pop() {
            self.prefix.truncate(length);
        }
    }

    /// The columns left for content once the prefix and the hanging indent are
    /// paid for. Never zero: a zero budget would drop the text rather than wrap
    /// it.
    fn available(&self, lead_width: usize) -> usize {
        self.width
            .saturating_sub(spans_width(&self.prefix) + lead_width)
            .max(1)
    }

    /// Emit a line, cutting it if it would overflow the terminal.
    ///
    /// Empty runs are dropped on the way in: a hanging indent of zero columns is
    /// still a span, and a span that draws nothing would make a caller who
    /// inspects the line's runs believe the line is styled when it is not.
    fn emit(&mut self, spans: Vec<Span>) {
        let spans: Vec<Span> = spans
            .into_iter()
            .filter(|span| !span.text.is_empty())
            .collect();
        let line = Line::new(self.style, spans);
        if line.width() > self.width {
            self.out.push(line.truncate(self.width));
        } else {
            self.out.push(line);
        }
    }

    /// Emit the blank line owed before a block, if one is owed.
    fn begin_block(&mut self) {
        if self.want_blank {
            let prefix = self.prefix.clone();
            self.emit(prefix);
            self.want_blank = false;
        }
    }

    /// Close the inline run that is still buffered before a block starts.
    ///
    /// A tight list item holds its text and then a nested list, and without
    /// this the item's own line would be emitted *after* the lines of the list
    /// nested inside it.
    fn flush_before_block(&mut self) {
        if !self.buffer.is_empty() {
            self.flush();
        }
    }

    /// Wrap the buffered inline content into lines and clear the buffer.
    fn flush(&mut self) {
        let lead = if self.marker_pending {
            self.marker_pending = false;
            std::mem::take(&mut self.first)
        } else {
            vec![Span::plain(" ".repeat(self.hang))]
        };
        let lead_width = spans_width(&lead);
        let available = self.available(lead_width);
        let prefix = self.prefix.clone();
        for (index, content) in wrap_spans(&self.buffer, available).into_iter().enumerate() {
            let mut spans = prefix.clone();
            if index == 0 {
                spans.extend(lead.clone());
            } else {
                spans.push(Span::plain(" ".repeat(lead_width)));
            }
            spans.extend(content);
            self.emit(spans);
        }
        self.buffer.clear();
    }

    fn flush_code(&mut self) {
        let Some(code) = self.code.take() else {
            return;
        };
        let available = self.available(self.hang);
        let prefix = self.prefix.clone();
        let hang = " ".repeat(self.hang);
        for content in highlight::highlight(&code.text, code.token.as_deref()) {
            // Code is wrapped verbatim: a prose wrapper would collapse the
            // indentation that makes the block readable.
            for wrapped in wrap_verbatim(&content, available) {
                let mut spans = prefix.clone();
                if self.hang > 0 {
                    spans.push(Span::plain(hang.clone()));
                }
                spans.extend(
                    wrapped
                        .into_iter()
                        .map(|span| Span::new(span.text, self.restyle(span.attr))),
                );
                self.emit(spans);
            }
        }
    }

    fn flush_table(&mut self) {
        let Some(table) = self.table.take() else {
            return;
        };
        let columns = table
            .alignments
            .len()
            .max(table.head.len())
            .max(table.rows.iter().map(Vec::len).max().unwrap_or(0));
        if columns == 0 {
            return;
        }

        // Three columns per gutter: a space, a bar and a space.
        const GAP: usize = 3;
        let mut widths = vec![0usize; columns];
        for row in std::iter::once(&table.head).chain(table.rows.iter()) {
            for (index, cell) in row.iter().enumerate() {
                if index < widths.len() {
                    widths[index] = widths[index].max(spans_width(cell));
                }
            }
        }
        let gutters = columns.saturating_sub(1) * GAP;
        let budget = self
            .width
            .saturating_sub(spans_width(&self.prefix) + self.hang)
            .saturating_sub(gutters);
        // Shrink the widest column until the table fits. The narrowest column is
        // already as small as it can usefully be, and the guard stops the loop
        // when nothing is left to give.
        let mut total: usize = widths.iter().sum();
        while total > budget {
            let mut widest = 0;
            for (index, width) in widths.iter().enumerate() {
                if *width > widths[widest] {
                    widest = index;
                }
            }
            if widths[widest] <= 1 {
                break;
            }
            widths[widest] -= 1;
            total -= 1;
        }

        let prefix = self.prefix.clone();
        let hang = " ".repeat(self.hang);
        let separator = Span::new(" │ ", rule_attr());
        let rule_join = Span::new("─┼─", rule_attr());
        for (row_index, row) in std::iter::once(&table.head)
            .chain(table.rows.iter())
            .enumerate()
        {
            let mut spans = prefix.clone();
            if self.hang > 0 {
                spans.push(Span::plain(hang.clone()));
            }
            for (column, column_width) in widths.iter().enumerate() {
                if column > 0 {
                    spans.push(separator.clone());
                }
                let empty: Vec<Span> = Vec::new();
                let cell = row.get(column).unwrap_or(&empty);
                let cell: Vec<Span> = if row_index == 0 {
                    // The header row is bold, which is the only thing that tells
                    // it apart from a body row once the rule is drawn.
                    cell.iter()
                        .map(|span| Span::new(span.text.clone(), span.attr.merge(Attr::bold())))
                        .collect()
                } else {
                    cell.clone()
                };
                let width = *column_width;
                let content = truncate_spans(&cell, width);
                let padding = width.saturating_sub(spans_width(&content));
                let alignment = table
                    .alignments
                    .get(column)
                    .copied()
                    .unwrap_or(Alignment::None);
                let (left, right) = match alignment {
                    Alignment::Right => (padding, 0),
                    Alignment::Center => (padding / 2, padding - padding / 2),
                    _ => (0, padding),
                };
                if left > 0 {
                    spans.push(Span::plain(" ".repeat(left)));
                }
                spans.extend(content);
                if right > 0 {
                    spans.push(Span::plain(" ".repeat(right)));
                }
            }
            self.emit(spans);
            if row_index == 0 {
                let mut rule = prefix.clone();
                if self.hang > 0 {
                    rule.push(Span::plain(hang.clone()));
                }
                for (column, width) in widths.iter().enumerate() {
                    if column > 0 {
                        rule.push(rule_join.clone());
                    }
                    rule.push(Span::new("─".repeat(*width), rule_attr()));
                }
                self.emit(rule);
            }
        }
    }

    fn emit_rule(&mut self) {
        let lead = " ".repeat(self.hang);
        let available = self.available(self.hang);
        let mut spans = self.prefix.clone();
        if self.hang > 0 {
            spans.push(Span::plain(lead));
        }
        spans.push(Span::new("─".repeat(available), rule_attr()));
        self.emit(spans);
    }

    fn task_marker(&mut self, checked: bool) {
        let (text, attr) = if checked {
            ("[x] ", task_done_attr())
        } else {
            ("[ ] ", marker_attr())
        };
        self.hang = wrap::width(text);
        self.first = vec![Span::new(text, attr)];
        self.marker_pending = true;
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                self.flush_before_block();
                self.begin_block();
                if !self.lists.is_empty() {
                    self.item_had_paragraph = true;
                }
            }
            Tag::Heading { level, .. } => {
                self.flush_before_block();
                self.begin_block();
                self.inline.push(heading_attr(level));
            }
            Tag::BlockQuote(_) => {
                self.flush_before_block();
                self.push_prefix(vec![Span::new("> ", quote_attr())]);
            }
            Tag::CodeBlock(kind) => {
                self.flush_before_block();
                self.begin_block();
                self.code = Some(CodeBlock {
                    token: fence_token(&kind),
                    text: String::new(),
                });
            }
            Tag::List(first) => {
                self.flush_before_block();
                self.begin_block();
                self.want_blank = false;
                self.lists.push(ListState {
                    ordered: first.is_some(),
                    next: first.unwrap_or(1),
                });
                // A nested list is indented by the marker of the item it sits
                // in, so its items line up with that item's text. At the top
                // level there is nothing to align to and nothing is added.
                self.hangs.push(self.hang);
                let indent = " ".repeat(self.hang);
                self.push_prefix(vec![Span::plain(indent)]);
            }
            Tag::Item => {
                self.flush_before_block();
                self.begin_block();
                self.item_had_paragraph = false;
                let marker = match self.lists.last_mut() {
                    Some(list) => {
                        let number = list.next;
                        list.next += 1;
                        if list.ordered {
                            format!("{number}. ")
                        } else {
                            "• ".to_owned()
                        }
                    }
                    None => "• ".to_owned(),
                };
                self.hang = wrap::width(&marker);
                self.first = vec![Span::new(marker, marker_attr())];
                self.marker_pending = true;
            }
            Tag::Emphasis => self.inline.push(Attr::italic()),
            Tag::Strong => self.inline.push(Attr::bold()),
            Tag::Strikethrough => self.inline.push(Attr::strike()),
            Tag::Link { dest_url, .. } => {
                self.links.push((dest_url.to_string(), self.buffer.len()));
                self.inline.push(link_attr());
            }
            Tag::Image { dest_url, .. } => {
                self.push_text("[image] ", url_attr());
                self.links.push((dest_url.to_string(), self.buffer.len()));
                self.inline.push(Attr::italic());
            }
            Tag::Table(alignments) => {
                self.flush_before_block();
                self.begin_block();
                self.table = Some(Table::new(alignments));
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(table) = self.table.as_mut() {
                    table.row = Vec::new();
                }
            }
            Tag::TableCell => self.buffer.clear(),
            Tag::HtmlBlock => {
                self.flush_before_block();
                self.begin_block();
                self.inline.push(html_attr());
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush();
                self.want_blank = true;
            }
            TagEnd::Heading(_) => {
                self.inline.pop();
                self.flush();
                self.want_blank = true;
            }
            TagEnd::BlockQuote(_) => {
                self.pop_prefix();
                self.want_blank = true;
            }
            TagEnd::List(_) => {
                self.lists.pop();
                self.pop_prefix();
                self.hang = self.hangs.pop().unwrap_or(0);
                self.want_blank = true;
            }
            TagEnd::Item => {
                if !self.buffer.is_empty() {
                    self.flush();
                }
                self.hang = 0;
                self.marker_pending = false;
                self.first.clear();
                self.want_blank = self.item_had_paragraph;
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.inline.pop();
            }
            TagEnd::Link | TagEnd::Image => {
                self.inline.pop();
                if let Some((url, start)) = self.links.pop() {
                    let start = start.min(self.buffer.len());
                    let visible: String = self.buffer[start..]
                        .iter()
                        .map(|span| span.text.as_str())
                        .collect();
                    // A terminal cannot make a link clickable, so the destination
                    // is shown — unless the text already is the destination.
                    if visible != url {
                        self.push_text(&format!(" ({url})"), url_attr());
                    }
                }
            }
            TagEnd::Table => {
                self.flush_table();
                self.want_blank = true;
            }
            TagEnd::TableHead => {
                if let Some(table) = self.table.as_mut() {
                    table.head = std::mem::take(&mut table.row);
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = self.table.as_mut() {
                    let row = std::mem::take(&mut table.row);
                    table.rows.push(row);
                }
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.buffer);
                if let Some(table) = self.table.as_mut() {
                    table.row.push(cell);
                }
            }
            TagEnd::HtmlBlock => {
                self.inline.pop();
                self.flush();
                self.want_blank = true;
            }
            // `CodeBlock` is closed by `event`, which owns the collected text.
            _ => {}
        }
    }

    fn event(&mut self, event: Event<'_>) {
        if self.code.is_some() {
            // Inside a fence nothing is Markdown: a stray tag is code, not
            // markup, and the highlighter needs the text verbatim.
            match &event {
                Event::Text(text) => {
                    if let Some(code) = self.code.as_mut() {
                        code.text.push_str(text);
                    }
                }
                Event::End(TagEnd::CodeBlock) => {
                    self.flush_code();
                    self.want_blank = true;
                }
                _ => {}
            }
            return;
        }
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => self.push_text(&text, Attr::NONE),
            Event::Code(text) => self.push_text(&text, code_attr()),
            // The delimiters are put back: a terminal cannot typeset the
            // formula, so the source is what the reader gets, marked as maths.
            Event::InlineMath(text) => self.push_text(&format!("${text}$"), math_attr()),
            Event::DisplayMath(text) => self.push_text(&format!("$${text}$$"), math_attr()),
            Event::Html(text) | Event::InlineHtml(text) => self.push_text(&text, html_attr()),
            Event::FootnoteReference(label) => self.push_text(&format!("[^{label}]"), url_attr()),
            Event::SoftBreak => self.push_text(" ", Attr::NONE),
            Event::HardBreak => self.flush(),
            Event::Rule => {
                self.begin_block();
                self.emit_rule();
                self.want_blank = true;
            }
            Event::TaskListMarker(checked) => self.task_marker(checked),
        }
    }

    fn empty_line(&self) -> Line {
        Line::new(self.style, self.prefix.clone())
    }

    fn finish(mut self) -> Vec<Line> {
        // A document that ends inside a construct still shows what it has.
        if !self.buffer.is_empty() {
            self.flush();
        }
        self.flush_code();
        self.flush_table();
        self.out
    }
}

/// Render `text` at `width`, one line per row of the terminal.
pub fn render(text: &str, width: usize, mode: Mode) -> Vec<Line> {
    let mut renderer = Renderer::new(width, mode);
    if text.is_empty() {
        return vec![renderer.empty_line()];
    }
    for event in Parser::new_ext(text, options()) {
        renderer.event(event);
    }
    renderer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(lines: &[Line]) -> Vec<String> {
        lines.iter().map(Line::text).collect()
    }

    fn prose(text: &str, width: usize) -> Vec<Line> {
        render(text, width, Mode::Prose)
    }

    fn attr_of(lines: &[Line], needle: &str) -> Option<Attr> {
        lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.text.contains(needle))
            .map(|span| span.attr)
    }

    #[test]
    fn an_empty_document_is_one_empty_line() {
        let lines = prose("", 40);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text(), "");
        assert_eq!(lines[0].style, Style::Assistant);
    }

    #[test]
    fn an_empty_reasoning_document_still_carries_its_quote_marker() {
        let lines = render("", 40, Mode::Reasoning);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text(), "> ");
        assert_eq!(lines[0].style, Style::Reasoning);
    }

    #[test]
    fn a_paragraph_wraps_and_keeps_its_words() {
        let lines = prose("one two three four", 10);
        assert_eq!(text_of(&lines), vec!["one two", "three four"]);
    }

    #[test]
    fn a_heading_drops_its_markers_and_is_bold() {
        let lines = prose("# Title\n\nbody", 40);
        assert_eq!(lines[0].text(), "Title");
        assert!(lines[0].spans.iter().all(|span| span.attr.bold));
        assert!(
            lines[0].spans[0].attr.underline,
            "the top heading stands out"
        );
    }

    #[test]
    fn a_second_level_heading_is_bold_but_not_underlined() {
        let lines = prose("## Title", 40);
        assert_eq!(lines[0].text(), "Title");
        assert!(lines[0].spans[0].attr.bold);
        assert!(!lines[0].spans[0].attr.underline);
    }

    #[test]
    fn inline_attributes_are_applied_and_their_markers_removed() {
        let lines = prose("a **bold** and *italic* and ~~gone~~ run", 60);
        assert_eq!(lines[0].text(), "a bold and italic and gone run");
        assert!(attr_of(&lines, "bold").unwrap().bold);
        assert!(attr_of(&lines, "italic").unwrap().italic);
        assert!(attr_of(&lines, "gone").unwrap().strike);
    }

    #[test]
    fn an_inline_code_span_loses_its_backticks_and_is_coloured() {
        let lines = prose("run `cargo test` now", 60);
        assert_eq!(lines[0].text(), "run cargo test now");
        assert_eq!(attr_of(&lines, "cargo").unwrap().color, Some(Color::Cyan));
    }

    #[test]
    fn a_link_shows_its_destination_because_a_terminal_cannot_follow_one() {
        let lines = prose("see [the docs](http://example.com)", 60);
        assert_eq!(lines[0].text(), "see the docs (http://example.com)");
        assert_eq!(
            attr_of(&lines, "the docs").unwrap().color,
            Some(Color::Blue)
        );
        assert!(attr_of(&lines, "http://example.com").unwrap().dim);
    }

    #[test]
    fn a_link_whose_text_is_its_destination_is_not_repeated() {
        let lines = prose("<http://example.com>", 60);
        assert_eq!(lines[0].text(), "http://example.com");
    }

    #[test]
    fn an_image_is_marked_and_keeps_its_destination() {
        let lines = prose("![a diagram](http://x/y.png)", 60);
        assert!(lines[0].text().starts_with("[image] "), "{:?}", lines[0]);
        assert!(lines[0].text().contains("http://x/y.png"));
    }

    #[test]
    fn math_keeps_its_source_and_is_marked_as_maths() {
        let lines = prose("when $a \\ne 0$ then", 60);
        assert_eq!(lines[0].text(), "when $a \\ne 0$ then");
        let attr = attr_of(&lines, "ne").unwrap();
        assert!(attr.dim && attr.italic);
    }

    #[test]
    fn display_math_keeps_both_delimiters() {
        let lines = prose("$$x = 1$$", 60);
        assert_eq!(lines[0].text(), "$$x = 1$$");
    }

    #[test]
    fn a_bullet_list_marks_each_item() {
        let lines = prose("- one\n- two\n", 40);
        assert_eq!(text_of(&lines), vec!["• one", "• two"]);
    }

    #[test]
    fn an_ordered_list_numbers_each_item() {
        let lines = prose("3. three\n4. four\n", 40);
        assert_eq!(text_of(&lines), vec!["3. three", "4. four"]);
    }

    #[test]
    fn a_task_list_shows_its_checkbox() {
        let lines = prose("- [ ] todo\n- [x] done\n", 40);
        assert_eq!(text_of(&lines), vec!["[ ] todo", "[x] done"]);
    }

    #[test]
    fn a_nested_list_is_indented_under_its_parent() {
        let lines = prose("- one\n  - two\n", 40);
        assert_eq!(text_of(&lines), vec!["• one", "  • two"]);
    }

    #[test]
    fn a_list_item_that_wraps_hangs_under_its_marker() {
        let lines = prose("- one two three four five", 12);
        assert_eq!(lines[0].text(), "• one two");
        assert!(lines[1].text().starts_with("  "), "{:?}", lines[1]);
        assert!(!lines[1].text().starts_with("• "));
    }

    #[test]
    fn a_blockquote_is_marked_on_every_line() {
        let lines = prose("> quoted text\n", 40);
        assert_eq!(lines[0].text(), "> quoted text");
    }

    #[test]
    fn a_fenced_block_is_highlighted_and_loses_its_fence() {
        let lines = prose("```rust\nlet x = 1;\n```\n", 40);
        assert_eq!(text_of(&lines), vec!["let x = 1;"]);
        assert!(
            lines[0].spans.len() > 1,
            "a keyword and a literal should not share a run: {:?}",
            lines[0]
        );
    }

    #[test]
    fn a_fenced_block_keeps_its_indentation() {
        let lines = prose("```\n    indented\n```\n", 40);
        assert_eq!(lines[0].text(), "    indented");
    }

    #[test]
    fn an_unterminated_fence_still_renders_what_was_typed() {
        let lines = prose("```rust\nlet x = 1;", 40);
        assert_eq!(text_of(&lines), vec!["let x = 1;"]);
    }

    #[test]
    fn a_horizontal_rule_fills_the_width() {
        let lines = prose("---", 20);
        assert_eq!(lines[0].width(), 20);
        assert!(lines[0].text().chars().all(|character| character == '─'));
    }

    #[test]
    fn a_table_aligns_its_columns_and_rules_its_header() {
        let lines = prose("| a | b |\n| - | - |\n| 1 | 2 |\n", 40);
        assert_eq!(text_of(&lines)[0], "a │ b");
        assert!(text_of(&lines)[1].contains('┼'), "{:?}", text_of(&lines));
        assert_eq!(text_of(&lines)[2], "1 │ 2");
    }

    #[test]
    fn a_table_right_aligns_the_column_that_asks_for_it() {
        let lines = prose("| a | b |\n| - | -: |\n| 1 | 22 |\n", 40);
        assert!(text_of(&lines)[2].ends_with("22"), "{:?}", text_of(&lines));
    }

    #[test]
    fn a_table_that_does_not_fit_is_shrunk_rather_than_overflowing() {
        let text = "| a very long header indeed | another long one |\n| - | - |\n| x | y |\n";
        for width in [8, 12, 20, 40] {
            for line in prose(text, width) {
                assert!(line.width() <= width, "{width}: {line:?}");
            }
        }
    }

    #[test]
    fn no_line_ever_exceeds_the_width() {
        let text = concat!(
            "# A heading that is quite long indeed\n\n",
            "A paragraph with **bold**, *italic*, `code`, a [link](http://example.com/very/long/path) ",
            "and some $math$ that runs on and on and on.\n\n",
            "- a list item that is long enough to need wrapping at a narrow width\n",
            "- [x] a task\n\n",
            "> a quote that is also long enough to wrap\n\n",
            "```rust\nfn main() { println!(\"a rather long line of code here\"); }\n```\n\n",
            "| column one | column two | column three |\n| - | - | - |\n| 1 | 2 | 3 |\n\n",
            "---\n\n",
            "Trailing paragraph.\n"
        );
        for width in [1, 2, 5, 10, 20, 40, 80] {
            for mode in [Mode::Prose, Mode::Reasoning] {
                for line in render(text, width, mode) {
                    assert!(
                        line.width() <= width,
                        "width {width} mode {mode:?}: {line:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn reasoning_quotes_every_line_and_drops_colour() {
        let lines = render("a **bold** run\n\n- item\n", 40, Mode::Reasoning);
        assert!(
            lines.iter().all(|line| line.text().starts_with("> ")),
            "{lines:?}"
        );
        assert!(lines.iter().all(|line| line.style == Style::Reasoning));
        for line in &lines {
            for span in &line.spans {
                assert_eq!(span.attr.color, None, "{span:?}");
            }
        }
    }

    #[test]
    fn reasoning_keeps_the_structure_of_the_document() {
        let lines = render("- one\n- two\n", 40, Mode::Reasoning);
        assert_eq!(text_of(&lines), vec!["> • one", "> • two"]);
    }

    #[test]
    fn reasoning_leaves_the_line_style_to_carry_the_dim_and_the_italic() {
        let lines = render("text", 40, Mode::Reasoning);
        assert_eq!(lines[0].style, Style::Reasoning);
        let attr = Style::Reasoning.attr();
        assert!(attr.dim && attr.italic);
    }

    #[test]
    fn blocks_are_separated_by_a_blank_line() {
        let lines = prose("one\n\ntwo", 40);
        assert_eq!(text_of(&lines), vec!["one", "", "two"]);
    }

    #[test]
    fn a_hard_break_ends_the_line_without_ending_the_block() {
        let lines = prose("one  \ntwo", 40);
        assert_eq!(text_of(&lines), vec!["one", "two"]);
    }

    #[test]
    fn a_soft_break_is_a_space() {
        let lines = prose("one\ntwo", 40);
        assert_eq!(text_of(&lines), vec!["one two"]);
    }

    #[test]
    fn raw_html_is_shown_dimmed_rather_than_swallowed() {
        let lines = prose("<div>hello</div>", 40);
        assert!(lines[0].text().contains("<div>"), "{:?}", lines[0]);
        assert!(lines[0].spans.iter().any(|span| span.attr.dim));
    }

    #[test]
    fn a_document_that_ends_mid_construct_still_renders() {
        for text in [
            "**unclosed",
            "- item with **unclosed",
            "> quote with `code",
            "| a | b |\n| - |",
            "```\nunclosed fence",
            "[link](",
        ] {
            let lines = prose(text, 40);
            assert!(!lines.is_empty(), "{text:?}");
            for line in lines {
                assert!(line.width() <= 40, "{text:?}: {line:?}");
            }
        }
    }

    #[test]
    fn a_zero_width_still_produces_lines_rather_than_panicking() {
        let lines = prose("some text", 0);
        assert!(!lines.is_empty());
    }
}

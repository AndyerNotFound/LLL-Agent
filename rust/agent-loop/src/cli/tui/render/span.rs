//! Spans and lines: the unit the renderer hands to the terminal.
//!
//! A [`Line`] is a line style plus the runs of text inside it. The plain
//! renderer produces one span per line; the rich renderer produces several, and
//! the terminal layer is the only place that turns them into escape sequences.
//!
//! # Why wrapping is reimplemented over spans
//!
//! [`wrap::wrap`] works on a string and would throw the attributes away. The
//! rules are copied rather than shared — break on whitespace, collapse runs of
//! spaces, break a word wider than the line at the column boundary, never leave
//! a trailing space — and [`wrap_spans`] is asserted to agree with
//! [`wrap::wrap`] on the text of every line it produces, because the input box
//! places its cursor with the string wrapper and draws with this one.

use super::super::wrap;
use super::attr::{Attr, Style};

/// One run of text sharing a set of attributes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub attr: Attr,
}

impl Span {
    pub fn new(text: impl Into<String>, attr: Attr) -> Self {
        Self {
            text: text.into(),
            attr,
        }
    }

    pub fn plain(text: impl Into<String>) -> Self {
        Self::new(text, Attr::NONE)
    }

    pub fn width(&self) -> usize {
        wrap::width(&self.text)
    }
}

/// The columns a run of spans occupies.
pub fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(Span::width).sum()
}

/// One styled line ready to draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub style: Style,
    pub spans: Vec<Span>,
}

impl Line {
    pub fn new(style: Style, spans: Vec<Span>) -> Self {
        Self { style, spans }
    }

    /// A line that is one unstyled run, which is what the plain renderer and
    /// every piece of chrome produce.
    pub fn plain(style: Style, text: impl Into<String>) -> Self {
        let text = text.into();
        if text.is_empty() {
            return Self {
                style,
                spans: Vec::new(),
            };
        }
        Self {
            style,
            spans: vec![Span::plain(text)],
        }
    }

    /// The text of the line, attributes dropped.
    pub fn text(&self) -> String {
        self.spans.iter().map(|span| span.text.as_str()).collect()
    }

    pub fn width(&self) -> usize {
        spans_width(&self.spans)
    }

    /// Append text, merging it into the last span when the attributes agree.
    ///
    /// A paragraph of plain prose would otherwise become one span per event,
    /// and the terminal would receive an escape sequence per word.
    pub fn push(&mut self, text: &str, attr: Attr) {
        if text.is_empty() {
            return;
        }
        if let Some(last) = self.spans.last_mut() {
            if last.attr == attr {
                last.text.push_str(text);
                return;
            }
        }
        self.spans.push(Span::new(text, attr));
    }

    pub fn push_span(&mut self, span: Span) {
        self.push(&span.text, span.attr);
    }

    pub fn extend(&mut self, spans: impl IntoIterator<Item = Span>) {
        for span in spans {
            self.push_span(span);
        }
    }

    /// Put a run in front of the line.
    pub fn prepend(&mut self, span: Span) {
        if span.text.is_empty() {
            return;
        }
        self.spans.insert(0, span);
    }

    /// The line cut to a column budget, marking the cut.
    pub fn truncate(&self, max: usize) -> Line {
        Line::new(self.style, truncate_spans(&self.spans, max))
    }
}

/// Cut a run of spans to a column budget, marking the cut with an ellipsis.
///
/// The ellipsis is one column, so the result never exceeds `max` unless `max`
/// is zero — the same contract [`wrap::truncate`] keeps for a string.
pub fn truncate_spans(spans: &[Span], max: usize) -> Vec<Span> {
    if max == 0 {
        return Vec::new();
    }
    if spans_width(spans) <= max {
        return spans.to_vec();
    }
    let budget = max - 1;
    let mut out: Vec<Span> = Vec::new();
    let mut used = 0;
    for span in spans {
        let mut taken = String::new();
        let mut full = false;
        for character in span.text.chars() {
            let next = used + wrap::char_width(character);
            if next > budget {
                full = true;
                break;
            }
            taken.push(character);
            used = next;
        }
        // What was taken before the budget ran out still belongs on screen;
        // dropping it here is how a cut loses its last characters.
        if !taken.is_empty() {
            out.push(Span::new(taken, span.attr));
        }
        if full {
            break;
        }
    }
    match out.last_mut() {
        Some(last) => last.text.push('…'),
        None => out.push(Span::plain("…")),
    }
    out
}

/// Wrap a run of spans without touching its whitespace.
///
/// [`wrap_spans`] is a prose wrapper: it breaks on spaces and collapses runs of
/// them, which is right for a sentence and wrong for code, where the indentation
/// *is* the content. This one keeps every character and breaks only at the
/// column boundary, so a code block survives being narrower than it is.
pub fn wrap_verbatim(spans: &[Span], max: usize) -> Vec<Vec<Span>> {
    if max == 0 {
        return Vec::new();
    }
    let characters = flatten(spans);
    let mut lines: Vec<Vec<(char, Attr)>> = Vec::new();
    let mut current: Vec<(char, Attr)> = Vec::new();
    let mut current_width = 0;
    for (character, attr) in characters {
        if character == '\n' {
            lines.push(std::mem::take(&mut current));
            current_width = 0;
            continue;
        }
        let character_width = wrap::char_width(character);
        if current_width + character_width > max && !current.is_empty() {
            lines.push(std::mem::take(&mut current));
            current_width = 0;
        }
        current.push((character, attr));
        current_width += character_width;
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(Vec::new());
    }
    lines.into_iter().map(to_spans).collect()
}

/// Wrap a run of spans to a column budget, breaking on whitespace where
/// possible.
///
/// The returned vector has one entry per displayed line and never contains a
/// newline; a `\n` in the input always starts a new line. The text of each
/// returned line is exactly what [`wrap::wrap`] would have produced for the
/// concatenated input, which is what lets the input box wrap its draft with
/// attributes and still place the cursor with the string wrapper.
pub fn wrap_spans(spans: &[Span], max: usize) -> Vec<Vec<Span>> {
    if max == 0 {
        return Vec::new();
    }
    let characters = flatten(spans);
    let mut lines: Vec<Vec<(char, Attr)>> = Vec::new();
    let mut start = 0;
    for (index, (character, _)) in characters.iter().enumerate() {
        if *character == '\n' {
            wrap_paragraph(&characters[start..index], max, &mut lines);
            start = index + 1;
        }
    }
    wrap_paragraph(&characters[start..], max, &mut lines);
    if lines.is_empty() {
        lines.push(Vec::new());
    }
    lines.into_iter().map(to_spans).collect()
}

fn flatten(spans: &[Span]) -> Vec<(char, Attr)> {
    let mut out = Vec::new();
    for span in spans {
        for character in span.text.chars() {
            out.push((character, span.attr));
        }
    }
    out
}

fn to_spans(characters: Vec<(char, Attr)>) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    for (character, attr) in characters {
        match spans.last_mut() {
            Some(last) if last.attr == attr => last.text.push(character),
            _ => spans.push(Span::new(character.to_string(), attr)),
        }
    }
    spans
}

/// Wrap one paragraph, mirroring `wrap::wrap_one` rule for rule.
fn wrap_paragraph(characters: &[(char, Attr)], max: usize, out: &mut Vec<Vec<(char, Attr)>>) {
    if characters.is_empty() {
        out.push(Vec::new());
        return;
    }
    let mut current: Vec<(char, Attr)> = Vec::new();
    let mut current_width = 0;
    // Whether a word has been placed on the current line, which decides whether
    // a separating space is owed.
    let mut has_word = false;
    let mut index = 0;

    while index < characters.len() {
        // A run of spaces collapses to the single separator the layout uses.
        if characters[index].0 == ' ' {
            index += 1;
            continue;
        }
        let start = index;
        while index < characters.len() && characters[index].0 != ' ' {
            index += 1;
        }
        let word = &characters[start..index];
        let word_width: usize = word
            .iter()
            .map(|(character, _)| wrap::char_width(*character))
            .sum();
        let separator = usize::from(has_word);

        // A word that does not fit after the separator starts a new line. This
        // is the case that a character-by-character loop gets wrong: it drops
        // the space and then glues the next word onto the previous one.
        if has_word && current_width + separator + word_width > max {
            out.push(std::mem::take(&mut current));
            current_width = 0;
            has_word = false;
        }

        // A single word wider than the whole line has to be broken, because
        // leaving it whole would overflow and corrupt every line below it.
        if word_width > max {
            for &(character, attr) in word {
                let character_width = wrap::char_width(character);
                if current_width + character_width > max && !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                    current_width = 0;
                }
                current.push((character, attr));
                current_width += character_width;
            }
            has_word = true;
            continue;
        }

        if has_word {
            // The separator takes the attributes of the word it introduces, so
            // a styled word does not drag a bare space into its own run.
            current.push((' ', word[0].1));
            current_width += 1;
        }
        current.extend_from_slice(word);
        current_width += word_width;
        has_word = true;
    }

    if !current.is_empty() {
        out.push(current);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(lines: &[Vec<Span>]) -> Vec<String> {
        lines
            .iter()
            .map(|spans| spans.iter().map(|span| span.text.as_str()).collect())
            .collect()
    }

    fn wrap_text(text: &str, max: usize) -> Vec<Vec<Span>> {
        wrap_spans(&[Span::plain(text)], max)
    }

    #[test]
    fn an_empty_run_wraps_to_one_empty_line() {
        assert_eq!(wrap_spans(&[], 10), vec![Vec::<Span>::new()]);
        assert_eq!(text_of(&wrap_text("", 10)), vec![String::new()]);
    }

    #[test]
    fn wrapping_to_zero_yields_nothing() {
        assert!(wrap_spans(&[Span::plain("abc")], 0).is_empty());
    }

    #[test]
    fn wrapping_breaks_on_spaces() {
        assert_eq!(
            text_of(&wrap_text("the quick brown fox", 10)),
            vec!["the quick", "brown fox"]
        );
    }

    #[test]
    fn wrapping_breaks_a_word_longer_than_the_line() {
        assert_eq!(
            text_of(&wrap_text("abcdefghij", 4)),
            vec!["abcd", "efgh", "ij"]
        );
    }

    #[test]
    fn wrapping_respects_an_explicit_newline() {
        assert_eq!(text_of(&wrap_text("a\nb", 10)), vec!["a", "b"]);
        assert_eq!(text_of(&wrap_text("a\n\nb", 10)), vec!["a", "", "b"]);
    }

    #[test]
    fn wrapping_counts_cjk_columns() {
        assert_eq!(text_of(&wrap_text("你好世界", 4)), vec!["你好", "世界"]);
    }

    #[test]
    fn wrapping_does_not_leave_a_trailing_space_before_a_break() {
        let lines = text_of(&wrap_text("aaaa bbbb", 4));
        assert_eq!(lines, vec!["aaaa", "bbbb"]);
        assert!(!lines[0].ends_with(' '));
    }

    #[test]
    fn wrapping_never_exceeds_the_budget() {
        for line in wrap_text("one two three four five", 7) {
            assert!(spans_width(&line) <= 7, "{line:?} exceeds the budget");
        }
    }

    /// The input box draws with this wrapper and places its cursor with
    /// [`wrap::wrap`], so the two must agree on where every line breaks.
    #[test]
    fn styled_wrapping_agrees_with_the_string_wrapper() {
        let samples = [
            "",
            "plain",
            "the quick brown fox jumps over the lazy dog",
            "a\nb\n\nc",
            "   leading and trailing   ",
            "supercalifragilisticexpialidocious",
            "你好世界你好世界你好世界",
            "mixed  spaces\tand 你好 wide words",
            "`code` and **bold** and a very long token that must break",
            "emoji 🙂🙂🙂 and text",
        ];
        for sample in samples {
            for max in [1, 2, 3, 5, 8, 13, 40] {
                assert_eq!(
                    text_of(&wrap_text(sample, max)),
                    wrap::wrap(sample, max),
                    "sample {sample:?} at width {max}"
                );
            }
        }
    }

    #[test]
    fn attributes_survive_a_wrap() {
        let spans = vec![
            Span::new("aaa ", Attr::bold()),
            Span::new("bbb ccc", Attr::italic()),
        ];
        let lines = wrap_spans(&spans, 4);
        assert_eq!(lines.len(), 3);
        assert!(lines[0].iter().any(|span| span.attr.bold));
        assert!(lines[1].iter().any(|span| span.attr.italic));
        assert_eq!(text_of(&lines), vec!["aaa", "bbb", "ccc"]);
    }

    #[test]
    fn adjacent_spans_with_the_same_attributes_merge() {
        let mut line = Line::plain(Style::Assistant, "");
        line.push("one ", Attr::NONE);
        line.push("two", Attr::NONE);
        line.push(" three", Attr::bold());
        line.push(" four", Attr::bold());
        assert_eq!(line.spans.len(), 2);
        assert_eq!(line.text(), "one two three four");
    }

    #[test]
    fn a_line_reports_its_text_and_width() {
        let line = Line::new(
            Style::Assistant,
            vec![Span::plain("ab"), Span::new("你好", Attr::bold())],
        );
        assert_eq!(line.text(), "ab你好");
        assert_eq!(line.width(), 6);
    }

    #[test]
    fn truncating_marks_the_cut_and_respects_columns() {
        let spans = vec![Span::plain("abcdef")];
        assert_eq!(
            truncate_spans(&spans, 4)
                .iter()
                .map(|span| span.text.as_str())
                .collect::<String>(),
            "abc…"
        );
        assert_eq!(truncate_spans(&spans, 6), spans);
        assert!(truncate_spans(&spans, 0).is_empty());
    }

    #[test]
    fn truncating_counts_columns_not_characters() {
        let spans = vec![Span::plain("你好世界")];
        let cut = truncate_spans(&spans, 4);
        assert_eq!(spans_width(&cut), 3);
        assert_eq!(
            cut.iter()
                .map(|span| span.text.as_str())
                .collect::<String>(),
            "你…"
        );
    }

    #[test]
    fn truncating_keeps_the_attributes_of_what_it_kept() {
        let spans = vec![Span::new("abcdef", Attr::italic())];
        let cut = truncate_spans(&spans, 3);
        assert!(cut.iter().all(|span| span.attr.italic));
    }

    #[test]
    fn verbatim_wrapping_keeps_indentation_and_runs_of_spaces() {
        let spans = vec![Span::plain("    indented")];
        assert_eq!(text_of(&wrap_verbatim(&spans, 20)), vec!["    indented"]);
        let spans = vec![Span::plain("a  b")];
        assert_eq!(text_of(&wrap_verbatim(&spans, 20)), vec!["a  b"]);
    }

    #[test]
    fn verbatim_wrapping_breaks_only_at_the_column_boundary() {
        let spans = vec![Span::plain("abcdefgh")];
        assert_eq!(text_of(&wrap_verbatim(&spans, 3)), vec!["abc", "def", "gh"]);
    }

    #[test]
    fn verbatim_wrapping_keeps_every_character() {
        for sample in ["", "a", "    x  y  ", "你好世界", "a\nb"] {
            let joined: String = text_of(&wrap_verbatim(&[Span::plain(sample)], 3)).join("");
            let expected: String = sample.chars().filter(|c| *c != '\n').collect();
            assert_eq!(joined, expected, "sample {sample:?}");
        }
    }

    #[test]
    fn verbatim_wrapping_never_exceeds_the_budget() {
        for line in wrap_verbatim(&[Span::plain("    a rather long line of code")], 5) {
            assert!(spans_width(&line) <= 5, "{line:?}");
        }
    }

    #[test]
    fn verbatim_wrapping_keeps_attributes() {
        let spans = vec![Span::new("abcdef", Attr::bold())];
        let lines = wrap_verbatim(&spans, 3);
        assert!(lines
            .iter()
            .all(|line| line.iter().all(|span| span.attr.bold)));
    }

    #[test]
    fn verbatim_wrapping_to_zero_yields_nothing() {
        assert!(wrap_verbatim(&[Span::plain("abc")], 0).is_empty());
    }

    #[test]
    fn prepending_puts_the_run_in_front() {
        let mut line = Line::plain(Style::ToolOutput, "body");
        line.prepend(Span::new("│ ", Attr::dim()));
        assert_eq!(line.text(), "│ body");
        line.prepend(Span::plain(""));
        assert_eq!(line.spans.len(), 2);
    }

    #[test]
    fn an_empty_plain_line_has_no_spans() {
        let line = Line::plain(Style::Assistant, "");
        assert!(line.spans.is_empty());
        assert_eq!(line.text(), "");
        assert_eq!(line.width(), 0);
    }
}

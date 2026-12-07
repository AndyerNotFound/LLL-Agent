//! Completion candidates and the popup that lists them.
//!
//! The popup is a value, not a widget: [`Popup`] holds the filtered candidates,
//! which one is selected, and the character span an accepted candidate replaces.
//! Everything here is pure, so "what does Tab do" is unit-tested without a
//! pseudo-terminal.
//!
//! # Why cycling keeps one list
//!
//! Accepting a candidate rewrites the draft, so the next Tab cannot re-filter
//! from the new text: `/he` completes to `/help`, and filtering on `help` again
//! would leave a list of one and make cycling impossible. The list is therefore
//! fixed when the popup opens; only the span moves, because the replacement text
//! has a different length. That is exactly how a chat prompt in Minecraft
//! behaves, and it is why Tab feels like a cycle rather than a search.

use super::editor::{Span, TokenKind};
use super::transcript::{Line, Style};
use super::wrap;

/// Most candidates kept for one popup.
///
/// Cycling through thousands of files is useless, and the work happens on every
/// keypress; eight rows are visible and the rest are one word away.
pub const MAX_CANDIDATES: usize = 64;

/// Rows the popup may cover, header included.
pub const MAX_ROWS: usize = 8;

/// What a candidate is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A `/` command name.
    Command,
    /// An argument of a command, such as a route name.
    Argument,
    /// A file behind an `@` reference.
    File,
}

impl Kind {
    /// Label used in the popup header.
    fn label(self) -> &'static str {
        match self {
            Self::Command => "commands",
            Self::Argument => "arguments",
            Self::File => "files",
        }
    }
}

impl From<TokenKind> for Kind {
    fn from(kind: TokenKind) -> Self {
        match kind {
            TokenKind::Command => Self::Command,
            TokenKind::Argument => Self::Argument,
            TokenKind::Mention => Self::File,
        }
    }
}

/// One completion candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// Text shown in the list, and what an accepted candidate inserts.
    pub display: String,
    /// Same text, kept separate so a future candidate can show one thing and
    /// insert another without touching the renderer.
    pub insert: String,
    /// A short note after the display text: a command summary or a directory.
    pub detail: String,
    pub kind: Kind,
}

impl Candidate {
    pub fn new(insert: impl Into<String>, detail: impl Into<String>, kind: Kind) -> Self {
        let insert = insert.into();
        Self::labeled(insert.clone(), insert, detail, kind)
    }

    /// A candidate whose listed text differs from what accepting it inserts.
    ///
    /// A command that takes an argument is listed as `/model` and inserts
    /// `/model `, so the next Tab completes the argument instead of closing the
    /// list and making the user type the space themselves.
    pub fn labeled(
        display: impl Into<String>,
        insert: impl Into<String>,
        detail: impl Into<String>,
        kind: Kind,
    ) -> Self {
        Self {
            display: display.into(),
            insert: insert.into(),
            detail: detail.into(),
            kind,
        }
    }
}

/// Rank candidates against what the user has typed.
///
/// Prefix matches come first, then substring matches, each group in the order it
/// was offered. A command is listed as `/help` but matched as `help`, because the
/// query excludes the slash.
pub fn rank(candidates: Vec<Candidate>, query: &str) -> Vec<Candidate> {
    if query.is_empty() {
        return candidates.into_iter().take(MAX_CANDIDATES).collect();
    }
    let needle = query.to_lowercase();
    let mut prefixed = Vec::new();
    let mut contained = Vec::new();
    for candidate in candidates {
        let haystack = match candidate.kind {
            Kind::Command => candidate.display.trim_start_matches('/').to_lowercase(),
            _ => candidate.display.to_lowercase(),
        };
        if haystack.starts_with(&needle) {
            prefixed.push(candidate);
        } else if haystack.contains(&needle) {
            contained.push(candidate);
        }
    }
    prefixed.extend(contained);
    prefixed.truncate(MAX_CANDIDATES);
    prefixed
}

/// An open completion popup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Popup {
    kind: Kind,
    /// What the user had typed when the list was built. Kept for the header.
    query: String,
    candidates: Vec<Candidate>,
    selected: usize,
    /// Characters the accepted candidate replaces; refreshed after each accept.
    span: Span,
}

impl Popup {
    /// Open a popup, or return `None` when there is nothing to offer.
    pub fn new(kind: Kind, query: String, candidates: Vec<Candidate>, span: Span) -> Option<Self> {
        if candidates.is_empty() {
            return None;
        }
        Some(Self {
            kind,
            query,
            candidates,
            selected: 0,
            span,
        })
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn candidates(&self) -> &[Candidate] {
        &self.candidates
    }

    pub fn selected(&self) -> Option<&Candidate> {
        self.candidates.get(self.selected)
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn span(&self) -> Span {
        self.span
    }

    /// Move the replaced span after the draft has been rewritten.
    pub fn set_span(&mut self, span: Span) {
        self.span = span;
    }

    /// Select the next candidate, wrapping at the end.
    pub fn advance(&mut self) {
        if !self.candidates.is_empty() {
            self.selected = (self.selected + 1) % self.candidates.len();
        }
    }

    /// Select the previous candidate, wrapping at the start.
    pub fn retreat(&mut self) {
        if !self.candidates.is_empty() {
            self.selected = (self.selected + self.candidates.len() - 1) % self.candidates.len();
        }
    }

    /// The rows to draw: a header, then the window of candidates around the
    /// selection.
    ///
    /// `max_rows` counts the header, so a popup under two rows draws nothing
    /// rather than a list with no explanation of what Tab does.
    pub fn lines(&self, width: usize, max_rows: usize) -> Vec<Line> {
        if width == 0 || max_rows < 2 {
            return Vec::new();
        }
        let title = format!(
            " {} · {}/{} · Tab cycles, Esc closes ",
            self.kind.label(),
            self.selected + 1,
            self.candidates.len()
        );
        let mut lines = vec![Line {
            style: Style::PanelTitle,
            text: wrap::truncate(&title, width),
        }];
        let visible = max_rows - 1;
        // Keep the selection inside the window without scrolling the log: the
        // popup is an overlay, so it must fit in the rows it was given.
        let first = if self.selected < visible {
            0
        } else {
            self.selected + 1 - visible
        };
        for (index, candidate) in self
            .candidates
            .iter()
            .enumerate()
            .skip(first)
            .take(visible)
        {
            let selected = index == self.selected;
            let marker = if selected { "› " } else { "  " };
            let detail = if candidate.detail.is_empty() {
                String::new()
            } else {
                format!("  {}", candidate.detail)
            };
            let text = format!("{marker}{}{detail}", candidate.display);
            lines.push(Line {
                style: if selected {
                    Style::PanelSelected
                } else {
                    Style::Panel
                },
                text: wrap::truncate(&text, width),
            });
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str) -> Candidate {
        Candidate::new(format!("/{name}"), "a command", Kind::Command)
    }

    #[test]
    fn an_empty_query_offers_every_candidate_in_order() {
        let candidates = rank(vec![command("help"), command("model")], "");
        assert_eq!(candidates[0].display, "/help");
        assert_eq!(candidates[1].display, "/model");
    }

    #[test]
    fn a_prefix_match_outranks_a_later_substring_match() {
        let ranked = rank(vec![command("settings"), command("model")], "s");
        assert_eq!(ranked[0].display, "/settings");
    }

    #[test]
    fn a_command_query_matches_without_the_leading_slash() {
        let ranked = rank(vec![command("help"), command("model")], "hel");
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].display, "/help");
    }

    #[test]
    fn ranking_is_case_insensitive() {
        let ranked = rank(vec![command("Help")], "hEl");
        assert_eq!(ranked.len(), 1);
    }

    #[test]
    fn a_query_with_no_match_yields_nothing() {
        assert!(rank(vec![command("help")], "zzz").is_empty());
    }

    #[test]
    fn the_list_is_capped() {
        let many = (0..MAX_CANDIDATES * 2)
            .map(|index| command(&format!("c{index}")))
            .collect();
        assert_eq!(rank(many, "").len(), MAX_CANDIDATES);
    }

    #[test]
    fn a_popup_needs_a_candidate_to_exist() {
        assert!(Popup::new(Kind::Command, String::new(), Vec::new(), Span::new(0, 0)).is_none());
    }

    #[test]
    fn advancing_wraps_from_the_last_candidate_to_the_first() {
        let mut popup = Popup::new(
            Kind::Command,
            String::new(),
            vec![command("a"), command("b")],
            Span::new(0, 1),
        )
        .unwrap();
        assert_eq!(popup.selected().unwrap().display, "/a");
        popup.advance();
        assert_eq!(popup.selected().unwrap().display, "/b");
        popup.advance();
        assert_eq!(popup.selected().unwrap().display, "/a");
    }

    #[test]
    fn retreating_wraps_from_the_first_candidate_to_the_last() {
        let mut popup = Popup::new(
            Kind::Command,
            String::new(),
            vec![command("a"), command("b")],
            Span::new(0, 1),
        )
        .unwrap();
        popup.retreat();
        assert_eq!(popup.selected().unwrap().display, "/b");
    }

    #[test]
    fn the_header_counts_the_selection_and_names_the_kind() {
        let popup = Popup::new(
            Kind::File,
            "src".into(),
            vec![Candidate::new("@src/a.rs", "src/", Kind::File)],
            Span::new(0, 3),
        )
        .unwrap();
        let lines = popup.lines(40, 4);
        assert!(lines[0].text.contains("files"), "{:?}", lines[0]);
        assert!(lines[0].text.contains("1/1"), "{:?}", lines[0]);
        assert!(lines[1].text.contains("@src/a.rs"), "{:?}", lines[1]);
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn the_selected_row_is_marked_and_styled() {
        let popup = Popup::new(
            Kind::Command,
            String::new(),
            vec![command("help"), command("model")],
            Span::new(0, 0),
        )
        .unwrap();
        let lines = popup.lines(40, 4);
        assert_eq!(lines[1].style, Style::PanelSelected);
        assert!(lines[1].text.starts_with("› "));
        assert_eq!(lines[2].style, Style::Panel);
        assert!(lines[2].text.starts_with("  "));
    }

    #[test]
    fn a_long_list_scrolls_to_keep_the_selection_visible() {
        let candidates = (0..10).map(|index| command(&format!("c{index}"))).collect();
        let mut popup =
            Popup::new(Kind::Command, String::new(), candidates, Span::new(0, 0)).unwrap();
        for _ in 0..9 {
            popup.advance();
        }
        let lines = popup.lines(40, 4);
        // Header plus three visible candidates; the tenth is on screen.
        assert_eq!(lines.len(), 4);
        assert!(lines[3].text.contains("/c9"), "{:?}", lines[3]);
        assert!(lines[3].text.starts_with("› "), "{:?}", lines[3]);
    }

    #[test]
    fn a_popup_too_short_for_a_header_draws_nothing() {
        let popup = Popup::new(
            Kind::Command,
            String::new(),
            vec![command("help")],
            Span::new(0, 0),
        )
        .unwrap();
        assert!(popup.lines(40, 1).is_empty());
        assert!(popup.lines(0, 8).is_empty());
    }

    #[test]
    fn rows_are_truncated_to_the_terminal_width() {
        let popup = Popup::new(
            Kind::Command,
            String::new(),
            vec![command("a-very-long-command-name")],
            Span::new(0, 0),
        )
        .unwrap();
        for line in popup.lines(10, 4) {
            assert!(wrap::width(&line.text) <= 10, "{line:?}");
        }
    }
}

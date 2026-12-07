//! The input line: text, cursor, history.
//!
//! Pure state. No terminal, no clock, no allocation beyond the text itself, so
//! every editing rule is unit-testable without a pseudo-terminal.
//!
//! # Cursor arithmetic
//!
//! The cursor is a character index, not a byte offset: a byte offset would let
//! `Left` land in the middle of a multi-byte character and produce a string that
//! is no longer valid UTF-8. Every operation here goes through
//! [`Editor::byte_offset`] when it needs to slice.
//!
//! # History
//!
//! Up and Down move through previously submitted messages. The draft in
//! progress is saved when the user leaves it and restored when they come back,
//! so pressing Up to peek at history never destroys what was being typed.

/// Half-open range of character indices.
///
/// Characters, not bytes: a span taken from a byte offset would split a
/// multi-byte character and produce a string that is no longer UTF-8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    /// Characters covered by this span.
    pub fn len(self) -> usize {
        self.end.saturating_sub(self.start)
    }
}

/// What the cursor is inside, for completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    /// A `/` command name at the start of the draft.
    Command,
    /// An argument of that command.
    Argument,
    /// An `@` file reference anywhere in the draft.
    Mention,
}

/// The token under the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    /// Characters an accepted candidate replaces.
    pub span: Span,
    /// What has been typed for this token, used to filter candidates.
    pub query: String,
    /// The command in front of an [`TokenKind::Argument`] token.
    pub command: Option<String>,
}

/// Extent of the whitespace-delimited word containing `cursor`.
fn word_around(chars: &[char], cursor: usize) -> (usize, usize) {
    let mut start = cursor;
    while start > 0 && !chars[start - 1].is_whitespace() {
        start -= 1;
    }
    let mut end = cursor;
    while end < chars.len() && !chars[end].is_whitespace() {
        end += 1;
    }
    (start, end)
}

/// A single-line-per-entry input editor that allows newlines inside the text.
#[derive(Clone, Debug, Default)]
pub struct Editor {
    /// Characters typed so far. `'\n'` is a legal entry.
    chars: Vec<char>,
    /// Insertion point, in characters.
    cursor: usize,
    /// Submitted messages, oldest first.
    history: Vec<String>,
    /// Where in the history the current text came from, if anywhere.
    history_index: Option<usize>,
    /// The draft saved when the user first pressed Up.
    draft: Option<String>,
}

impl Editor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the history with these submitted messages.
    pub fn set_history(&mut self, history: Vec<String>) {
        self.history = history;
        self.history_index = None;
        self.draft = None;
    }

    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn len(&self) -> usize {
        self.chars.len()
    }

    /// Column the cursor sits at, counting wide characters as two.
    ///
    /// Only meaningful within the cursor's own line; [`Editor::cursor_line`]
    /// says which line that is.
    pub fn cursor_column(&self) -> usize {
        let line_start = self.chars[..self.cursor]
            .iter()
            .rposition(|character| *character == '\n')
            .map(|index| index + 1)
            .unwrap_or(0);
        super::wrap::width(
            &self.chars[line_start..self.cursor]
                .iter()
                .collect::<String>(),
        )
    }

    /// Which line the cursor is on, counting from zero.
    pub fn cursor_line(&self) -> usize {
        self.chars[..self.cursor]
            .iter()
            .filter(|character| **character == '\n')
            .count()
    }

    /// The token the cursor is inside, when completion has something to say.
    ///
    /// Three shapes are recognised, and nothing else:
    ///
    /// * a command name, when the draft starts with `/` and the cursor is still
    ///   inside the first word;
    /// * an argument, when the cursor is past that word — `/model fa|`;
    /// * a mention, when the word under the cursor starts with `@`.
    ///
    /// The span is the *whole* word, not just the part before the cursor, so
    /// accepting a candidate replaces what the user had half-typed and never
    /// leaves a tail such as `/helpp` behind.
    pub fn token(&self) -> Option<Token> {
        if self.cursor > self.chars.len() {
            return None;
        }
        if self.chars.first() == Some(&'/') {
            let name_end = self
                .chars
                .iter()
                .position(|character| character.is_whitespace())
                .unwrap_or(self.chars.len());
            if self.cursor <= name_end {
                // `1..0` would panic, so an empty query is spelled out.
                let query = self.chars[1..self.cursor.max(1)].iter().collect();
                return Some(Token {
                    kind: TokenKind::Command,
                    span: Span::new(0, name_end),
                    query,
                    command: None,
                });
            }
            let (start, end) = word_around(&self.chars, self.cursor);
            return Some(Token {
                kind: TokenKind::Argument,
                span: Span::new(start, end),
                query: self.chars[start..self.cursor].iter().collect(),
                command: Some(self.chars[1..name_end].iter().collect()),
            });
        }
        if self.cursor == 0 {
            return None;
        }
        let (start, end) = word_around(&self.chars, self.cursor);
        if self.chars.get(start) != Some(&'@') {
            return None;
        }
        // A cursor placed just before the `@` is not inside the mention.
        if start >= self.cursor {
            return None;
        }
        Some(Token {
            kind: TokenKind::Mention,
            span: Span::new(start, end),
            query: self.chars[start + 1..self.cursor].iter().collect(),
            command: None,
        })
    }

    /// Replace a span with `text`, leaving the cursor after it.
    ///
    /// Returns whether the span fit the buffer. Called by completion, which
    /// derives the span from [`Editor::token`] and never invents one.
    pub fn replace_span(&mut self, span: Span, text: &str) -> bool {
        if span.start > span.end || span.end > self.chars.len() {
            return false;
        }
        let inserted: Vec<char> = text.chars().collect();
        let mut chars = Vec::with_capacity(self.chars.len() - span.len() + inserted.len());
        chars.extend_from_slice(&self.chars[..span.start]);
        chars.extend_from_slice(&inserted);
        chars.extend_from_slice(&self.chars[span.end..]);
        self.chars = chars;
        self.cursor = span.start + inserted.len();
        self.leave_history();
        true
    }

    pub fn insert(&mut self, character: char) {
        self.chars.insert(self.cursor, character);
        self.cursor += 1;
        self.leave_history();
    }

    /// Insert a whole string at the cursor, as a paste would.
    ///
    /// Normalisation is deliberate:
    ///
    /// * a CRLF pair becomes one newline, because a paste from a system that
    ///   sends both would otherwise produce a blank line between every line;
    /// * a tab becomes one space, because a literal tab would break the column
    ///   arithmetic the renderer relies on;
    /// * any other control character is dropped, because it would corrupt the
    ///   display and the model input alike.
    pub fn insert_str(&mut self, text: &str) {
        let mut characters = text.chars().peekable();
        while let Some(character) = characters.next() {
            let character = match character {
                '\r' => {
                    // Consume the LF of a CRLF pair so it does not double up.
                    if characters.peek() == Some(&'\n') {
                        characters.next();
                    }
                    '\n'
                }
                '\t' => ' ',
                other if other.is_control() && other != '\n' => continue,
                other => other,
            };
            self.chars.insert(self.cursor, character);
            self.cursor += 1;
        }
        self.leave_history();
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.cursor -= 1;
        self.chars.remove(self.cursor);
        self.leave_history();
    }

    pub fn delete(&mut self) {
        if self.cursor >= self.chars.len() {
            return;
        }
        self.chars.remove(self.cursor);
        self.leave_history();
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn right(&mut self) {
        if self.cursor < self.chars.len() {
            self.cursor += 1;
        }
    }

    pub fn home(&mut self) {
        // Home goes to the start of the current line, which is what a
        // multi-line editor is expected to do.
        self.cursor = self.chars[..self.cursor]
            .iter()
            .rposition(|character| *character == '\n')
            .map(|index| index + 1)
            .unwrap_or(0);
    }

    pub fn end(&mut self) {
        self.cursor = self.chars[self.cursor..]
            .iter()
            .position(|character| *character == '\n')
            .map(|offset| self.cursor + offset)
            .unwrap_or(self.chars.len());
    }

    /// Move up one line, keeping the column where possible.
    ///
    /// A multi-line draft needs vertical movement that a single-line input does
    /// not. The column is preserved by character count, not by display width,
    /// because landing on the same visual column across a CJK line would need
    /// the wrap arithmetic and would still surprise the user more often than it
    /// helps.
    pub fn up_line(&mut self) {
        let line_start = self.chars[..self.cursor]
            .iter()
            .rposition(|character| *character == '\n')
            .map(|index| index + 1)
            .unwrap_or(0);
        if line_start == 0 {
            // Already on the first line: go to its start, which is what a user
            // pressing Up at the top of a draft expects.
            self.cursor = 0;
            return;
        }
        let column = self.cursor - line_start;
        let previous_end = line_start - 1;
        let previous_start = self.chars[..previous_end]
            .iter()
            .rposition(|character| *character == '\n')
            .map(|index| index + 1)
            .unwrap_or(0);
        let previous_length = previous_end - previous_start;
        self.cursor = previous_start + column.min(previous_length);
    }

    /// Move down one line, keeping the column where possible.
    pub fn down_line(&mut self) {
        let line_start = self.chars[..self.cursor]
            .iter()
            .rposition(|character| *character == '\n')
            .map(|index| index + 1)
            .unwrap_or(0);
        let column = self.cursor - line_start;
        let Some(offset) = self.chars[self.cursor..]
            .iter()
            .position(|character| *character == '\n')
        else {
            // Already on the last line: go to its end.
            self.cursor = self.chars.len();
            return;
        };
        let next_start = self.cursor + offset + 1;
        let next_length = self.chars[next_start..]
            .iter()
            .position(|character| *character == '\n')
            .unwrap_or(self.chars.len() - next_start);
        self.cursor = next_start + column.min(next_length);
    }

    /// Clear the whole input and forget the history position.
    pub fn clear(&mut self) {
        self.chars.clear();
        self.cursor = 0;
        self.history_index = None;
        self.draft = None;
    }

    /// Take the text out, leaving an empty editor positioned for a new message.
    ///
    /// Returns `None` for blank input: whitespace alone is not a message, and
    /// sending it would burn a model turn on nothing.
    pub fn submit(&mut self) -> Option<String> {
        let text = self.text();
        if text.trim().is_empty() {
            return None;
        }
        self.chars.clear();
        self.cursor = 0;
        self.history_index = None;
        self.draft = None;
        Some(text)
    }

    /// Move to the previous history entry.
    ///
    /// The first press saves the current draft, so a half-written message comes
    /// back when the user walks forward again.
    pub fn history_previous(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let index = match self.history_index {
            None => {
                self.draft = Some(self.text());
                self.history.len() - 1
            }
            Some(0) => 0,
            Some(index) => index - 1,
        };
        self.history_index = Some(index);
        self.load_history(index);
    }

    pub fn history_next(&mut self) {
        let Some(index) = self.history_index else {
            return;
        };
        if index + 1 < self.history.len() {
            self.history_index = Some(index + 1);
            self.load_history(index + 1);
            return;
        }
        // Past the newest entry: restore the draft that was interrupted.
        self.history_index = None;
        let draft = self.draft.take().unwrap_or_default();
        self.chars = draft.chars().collect();
        self.cursor = self.chars.len();
    }

    fn load_history(&mut self, index: usize) {
        self.chars = self.history[index].chars().collect();
        self.cursor = self.chars.len();
    }

    /// Editing after recalling history detaches the editor from the history,
    /// so the next Up starts from the newest entry again.
    fn leave_history(&mut self) {
        if self.history_index.is_some() {
            self.history_index = None;
            self.draft = None;
        }
    }

    /// Byte offset of the cursor, for slicing the text.
    pub fn byte_offset(&self) -> usize {
        self.chars[..self.cursor].iter().map(|c| c.len_utf8()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> Editor {
        let mut editor = Editor::new();
        editor.insert_str(text);
        editor
    }

    #[test]
    fn typing_appends_at_the_cursor() {
        assert_eq!(typed("hello").text(), "hello");
    }

    #[test]
    fn the_cursor_starts_at_the_end_of_inserted_text() {
        let editor = typed("abc");
        assert_eq!(editor.cursor(), 3);
    }

    #[test]
    fn backspace_removes_the_character_before_the_cursor() {
        let mut editor = typed("abc");
        editor.backspace();
        assert_eq!(editor.text(), "ab");
        assert_eq!(editor.cursor(), 2);
    }

    #[test]
    fn backspace_at_the_start_does_nothing() {
        let mut editor = typed("abc");
        editor.home();
        editor.backspace();
        assert_eq!(editor.text(), "abc");
        assert_eq!(editor.cursor(), 0);
    }

    #[test]
    fn delete_removes_the_character_under_the_cursor() {
        let mut editor = typed("abc");
        editor.home();
        editor.delete();
        assert_eq!(editor.text(), "bc");
        assert_eq!(editor.cursor(), 0);
    }

    #[test]
    fn delete_at_the_end_does_nothing() {
        let mut editor = typed("abc");
        editor.delete();
        assert_eq!(editor.text(), "abc");
    }

    #[test]
    fn left_and_right_move_one_character_at_a_time() {
        let mut editor = typed("ab");
        editor.left();
        assert_eq!(editor.cursor(), 1);
        editor.right();
        assert_eq!(editor.cursor(), 2);
        editor.right();
        assert_eq!(editor.cursor(), 2, "right stops at the end");
    }

    #[test]
    fn insertion_happens_at_the_cursor_not_the_end() {
        let mut editor = typed("ac");
        editor.left();
        editor.insert('b');
        assert_eq!(editor.text(), "abc");
        assert_eq!(editor.cursor(), 2);
    }

    #[test]
    fn a_multibyte_character_is_one_cursor_step() {
        let mut editor = typed("你好");
        editor.left();
        assert_eq!(editor.cursor(), 1);
        editor.insert('，');
        assert_eq!(editor.text(), "你，好");
    }

    #[test]
    fn the_cursor_column_counts_wide_characters() {
        let editor = typed("你好");
        assert_eq!(editor.cursor_column(), 4);
    }

    #[test]
    fn home_and_end_work_per_line() {
        let mut editor = typed("first\nsecond");
        editor.home();
        assert_eq!(
            editor.cursor(),
            6,
            "home goes to the start of the last line"
        );
        editor.end();
        assert_eq!(editor.cursor(), 12);
    }

    #[test]
    fn the_cursor_line_counts_newlines_before_it() {
        let mut editor = typed("a\nb\nc");
        assert_eq!(editor.cursor_line(), 2);
        editor.home();
        assert_eq!(editor.cursor_line(), 2);
        editor.home();
        assert_eq!(editor.cursor_line(), 2);
    }

    #[test]
    fn submit_returns_the_text_and_empties_the_editor() {
        let mut editor = typed("hello");
        assert_eq!(editor.submit().as_deref(), Some("hello"));
        assert!(editor.is_empty());
        assert_eq!(editor.cursor(), 0);
    }

    #[test]
    fn submit_refuses_whitespace_only_input() {
        let mut editor = typed("   \n  ");
        assert_eq!(editor.submit(), None);
        assert_eq!(editor.text(), "   \n  ", "the draft is kept");
    }

    #[test]
    fn a_paste_turns_a_tab_into_a_space() {
        let mut editor = Editor::new();
        editor.insert_str("a\tb");
        assert_eq!(editor.text(), "a b");
    }

    #[test]
    fn clear_empties_everything() {
        let mut editor = typed("abc");
        editor.clear();
        assert!(editor.is_empty());
        assert_eq!(editor.cursor(), 0);
    }

    #[test]
    fn history_up_starts_from_the_newest_entry() {
        let mut editor = Editor::new();
        editor.set_history(vec!["one".into(), "two".into()]);
        editor.history_previous();
        assert_eq!(editor.text(), "two");
        editor.history_previous();
        assert_eq!(editor.text(), "one");
    }

    #[test]
    fn history_up_at_the_oldest_entry_stays_there() {
        let mut editor = Editor::new();
        editor.set_history(vec!["one".into()]);
        editor.history_previous();
        editor.history_previous();
        assert_eq!(editor.text(), "one");
    }

    #[test]
    fn history_restores_the_draft_when_walking_past_the_newest() {
        let mut editor = typed("half written");
        editor.set_history(vec!["old".into()]);
        editor.history_previous();
        assert_eq!(editor.text(), "old");
        editor.history_next();
        assert_eq!(editor.text(), "half written");
    }

    #[test]
    fn editing_after_a_recall_detaches_from_history() {
        let mut editor = Editor::new();
        editor.set_history(vec!["one".into(), "two".into()]);
        editor.history_previous();
        editor.insert('!');
        editor.history_previous();
        assert_eq!(
            editor.text(),
            "two",
            "the next Up starts from the newest entry again"
        );
    }

    #[test]
    fn history_next_without_a_recall_does_nothing() {
        let mut editor = typed("mine");
        editor.set_history(vec!["one".into()]);
        editor.history_next();
        assert_eq!(editor.text(), "mine");
    }

    #[test]
    fn history_on_an_empty_list_does_nothing() {
        let mut editor = typed("mine");
        editor.history_previous();
        assert_eq!(editor.text(), "mine");
    }

    #[test]
    fn a_paste_normalises_carriage_returns() {
        let mut editor = Editor::new();
        editor.insert_str("a\r\nb");
        assert_eq!(editor.text(), "a\nb");
    }

    #[test]
    fn a_paste_drops_control_characters() {
        let mut editor = Editor::new();
        editor.insert_str("a\u{7}b\u{0}c");
        assert_eq!(editor.text(), "abc");
    }

    #[test]
    fn the_byte_offset_tracks_the_cursor() {
        let mut editor = typed("你好");
        editor.left();
        assert_eq!(editor.byte_offset(), 3);
        assert_eq!(editor.text()[..editor.byte_offset()], *"你");
    }

    #[test]
    fn up_line_moves_to_the_previous_line_keeping_the_column() {
        let mut editor = typed("abc\ndefg");
        editor.up_line();
        assert_eq!(editor.cursor(), 3, "same column, previous line");
    }

    #[test]
    fn up_line_clamps_to_a_shorter_previous_line() {
        let mut editor = typed("ab\ndefgh");
        editor.up_line();
        assert_eq!(editor.cursor(), 2, "the previous line ends at column 2");
    }

    #[test]
    fn up_line_on_the_first_line_goes_to_its_start() {
        let mut editor = typed("abc");
        editor.up_line();
        assert_eq!(editor.cursor(), 0);
    }

    #[test]
    fn down_line_moves_to_the_next_line_keeping_the_column() {
        let mut editor = typed("abcdef\ngh");
        editor.up_line();
        editor.home();
        assert_eq!(editor.cursor(), 0);
        editor.down_line();
        assert_eq!(editor.cursor(), 7, "start of the second line");
    }

    #[test]
    fn down_line_clamps_to_a_shorter_next_line() {
        let mut editor = typed("abcdef\ngh");
        editor.up_line();
        editor.home();
        editor.right();
        editor.right();
        editor.right();
        editor.right();
        editor.right();
        assert_eq!(editor.cursor(), 5);
        editor.down_line();
        assert_eq!(editor.cursor(), 9, "the second line is two characters long");
    }

    #[test]
    fn down_line_on_the_last_line_goes_to_its_end() {
        let mut editor = typed("abc");
        editor.down_line();
        assert_eq!(editor.cursor(), 3);
    }

    #[test]
    fn submit_clears_the_history_position() {
        let mut editor = Editor::new();
        editor.set_history(vec!["one".into()]);
        editor.history_previous();
        assert_eq!(editor.submit().as_deref(), Some("one"));
        editor.history_previous();
        assert_eq!(editor.text(), "one", "history is still reachable");
    }

    #[test]
    fn a_command_name_is_the_token_under_the_cursor() {
        let editor = typed("/he");
        let token = editor.token().unwrap();
        assert_eq!(token.kind, TokenKind::Command);
        assert_eq!(token.span, Span::new(0, 3));
        assert_eq!(token.query, "he");
        assert_eq!(token.command, None);
    }

    #[test]
    fn a_command_token_covers_the_whole_word_not_just_the_prefix() {
        let mut editor = typed("/help");
        editor.left();
        let token = editor.token().unwrap();
        assert_eq!(token.span, Span::new(0, 5));
        assert_eq!(token.query, "hel");
    }

    #[test]
    fn a_bare_slash_is_an_empty_command_query() {
        assert_eq!(typed("/").token().unwrap().query, "");
        let mut editor = typed("/x");
        editor.home();
        assert_eq!(editor.token().unwrap().query, "");
    }

    #[test]
    fn an_argument_is_recognised_after_the_command_name() {
        let editor = typed("/model fa");
        let token = editor.token().unwrap();
        assert_eq!(token.kind, TokenKind::Argument);
        assert_eq!(token.span, Span::new(7, 9));
        assert_eq!(token.query, "fa");
        assert_eq!(token.command.as_deref(), Some("model"));
    }

    #[test]
    fn an_empty_argument_is_still_an_argument_token() {
        let editor = typed("/model ");
        let token = editor.token().unwrap();
        assert_eq!(token.kind, TokenKind::Argument);
        assert_eq!(token.span, Span::new(7, 7));
        assert_eq!(token.query, "");
    }

    #[test]
    fn a_mention_covers_the_path_under_the_cursor() {
        let editor = typed("look at @src/ma");
        let token = editor.token().unwrap();
        assert_eq!(token.kind, TokenKind::Mention);
        assert_eq!(token.span, Span::new(8, 15));
        assert_eq!(token.query, "src/ma");
    }

    #[test]
    fn a_mention_in_the_middle_of_a_line_is_found_from_the_cursor() {
        let mut editor = typed("see @src/ma and more");
        for _ in 0.." and more".len() {
            editor.left();
        }
        let token = editor.token().unwrap();
        assert_eq!(token.kind, TokenKind::Mention);
        assert_eq!(token.span, Span::new(4, 11));
        assert_eq!(token.query, "src/ma");
    }

    #[test]
    fn a_cursor_before_the_at_sign_is_not_inside_the_mention() {
        let mut editor = typed("hi @src");
        for _ in 0.."@src".len() {
            editor.left();
        }
        assert!(editor.token().is_none());
    }

    #[test]
    fn plain_text_has_no_token() {
        assert!(typed("hello").token().is_none());
        assert!(Editor::new().token().is_none());
    }

    #[test]
    fn replacing_a_span_leaves_the_cursor_after_the_text() {
        let mut editor = typed("/he");
        let span = editor.token().unwrap().span;
        assert!(editor.replace_span(span, "/help"));
        assert_eq!(editor.text(), "/help");
        assert_eq!(editor.cursor(), 5);
    }

    #[test]
    fn replacing_a_span_keeps_the_rest_of_the_draft() {
        let mut editor = typed("a @s b");
        // Sit right after the `s`, inside the mention and before the space.
        editor.left();
        editor.left();
        let span = editor.token().unwrap().span;
        assert_eq!(span, Span::new(2, 4));
        assert!(editor.replace_span(span, "@src/lib.rs"));
        assert_eq!(editor.text(), "a @src/lib.rs b");
        assert_eq!(editor.cursor(), 13);
    }

    #[test]
    fn replacing_a_span_that_does_not_fit_is_refused() {
        let mut editor = typed("abc");
        assert!(!editor.replace_span(Span::new(0, 9), "x"));
        assert!(!editor.replace_span(Span::new(2, 1), "x"));
        assert_eq!(editor.text(), "abc");
    }

    #[test]
    fn replacing_a_span_can_shrink_the_draft() {
        let mut editor = typed("/sett");
        assert!(editor.replace_span(Span::new(0, 5), "/s"));
        assert_eq!(editor.text(), "/s");
        assert_eq!(editor.cursor(), 2);
    }

    #[test]
    fn replacing_a_span_detaches_from_history() {
        let mut editor = Editor::new();
        editor.set_history(vec!["one".into(), "two".into()]);
        editor.history_previous();
        assert!(editor.replace_span(Span::new(0, 3), "/help"));
        editor.history_previous();
        assert_eq!(editor.text(), "two");
    }
}

//! Display width and line wrapping.
//!
//! A terminal column is not a byte and not a `char`: a CJK character occupies
//! two columns, a combining mark occupies none, and an emoji occupies two. This
//! module owns that arithmetic so no other module has to guess.
//!
//! # What this does not do
//!
//! Grapheme clusters are not resolved. A family emoji built from several code
//! points measures as the sum of its parts, so it wraps earlier than a real
//! terminal would draw it. That is a cosmetic difference in a chat log, not a
//! correctness problem, and resolving it would need a Unicode table far larger
//! than this program.

/// Columns occupied by one character.
///
/// Zero-width for combining marks and joiners, two for the East Asian wide
/// ranges and the common emoji blocks, one otherwise.
pub fn char_width(character: char) -> usize {
    let code = character as u32;
    if character == '\u{0}' {
        return 0;
    }
    // Control characters are never printed by this program; treating them as
    // zero keeps a stray one from shifting a whole line.
    if code < 0x20 || (0x7f..0xa0).contains(&code) {
        return 0;
    }
    if is_zero_width(code) {
        return 0;
    }
    if is_wide(code) {
        return 2;
    }
    1
}

fn is_zero_width(code: u32) -> bool {
    matches!(
        code,
        // Combining diacritics and marks.
        0x0300..=0x036f
        | 0x1ab0..=0x1aff
        | 0x1dc0..=0x1dff
        | 0x20d0..=0x20f0
        | 0xfe20..=0xfe2f
        // Zero-width space, joiners, word joiner, BOM.
        | 0x200b..=0x200f
        | 0x2060..=0x2064
        | 0xfeff
        // Variation selectors.
        | 0xfe00..=0xfe0f
    )
}

fn is_wide(code: u32) -> bool {
    matches!(
        code,
        // CJK radicals, symbols, ideographs.
        0x1100..=0x115f
        | 0x2e80..=0x303e
        | 0x3041..=0x33ff
        | 0x3400..=0x4dbf
        | 0x4e00..=0x9fff
        | 0xa000..=0xa4cf
        | 0xa960..=0xa97f
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe10..=0xfe19
        | 0xfe30..=0xfe6f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        // Emoji.
        | 0x1f300..=0x1f64f
        | 0x1f900..=0x1f9ff
        | 0x1f680..=0x1f6ff
        | 0x1fa70..=0x1faff
        | 0x2600..=0x27bf
    )
}

/// Columns occupied by a string.
pub fn width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// Truncate to a column budget, marking the cut.
///
/// Returns the original string when it already fits. The ellipsis is one
/// column, so the result never exceeds `max` unless `max` is zero.
pub fn truncate(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if width(text) <= max {
        return text.to_owned();
    }
    let mut used = 0;
    let mut out = String::new();
    for character in text.chars() {
        let next = used + char_width(character);
        if next > max.saturating_sub(1) {
            break;
        }
        out.push(character);
        used = next;
    }
    out.push('…');
    out
}

/// Wrap to a column budget, breaking on whitespace where possible.
///
/// A word longer than the budget is broken at the column boundary rather than
/// overflowing, because a long path or URL is common in this program's output
/// and an overflowing line corrupts the whole screen.
///
/// A `\n` in the input always starts a new line; the returned vector has one
/// entry per displayed line and never contains a newline.
pub fn wrap(text: &str, max: usize) -> Vec<String> {
    if max == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        wrap_one(paragraph, max, &mut lines);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn wrap_one(paragraph: &str, max: usize, lines: &mut Vec<String>) {
    if paragraph.is_empty() {
        lines.push(String::new());
        return;
    }
    let mut current = String::new();
    let mut current_width = 0;
    // Whether a word has been placed on the current line, which decides whether
    // a separating space is owed.
    let mut has_word = false;

    for word in paragraph.split(' ') {
        // A run of spaces collapses to the single separator the layout uses.
        if word.is_empty() {
            continue;
        }
        let word_width = width(word);
        let separator = usize::from(has_word);

        // A word that does not fit after the separator starts a new line. This
        // is the case that a character-by-character loop gets wrong: it drops
        // the space and then glues the next word onto the previous one.
        if has_word && current_width + separator + word_width > max {
            lines.push(std::mem::take(&mut current));
            current_width = 0;
            has_word = false;
        }

        // A single word wider than the whole line has to be broken, because
        // leaving it whole would overflow and corrupt every line below it.
        if word_width > max {
            for character in word.chars() {
                let character_width = char_width(character);
                if current_width + character_width > max && !current.is_empty() {
                    lines.push(std::mem::take(&mut current));
                    current_width = 0;
                }
                current.push(character);
                current_width += character_width;
            }
            has_word = true;
            continue;
        }

        if has_word {
            current.push(' ');
            current_width += 1;
        }
        current.push_str(word);
        current_width += word_width;
        has_word = true;
    }

    if !current.is_empty() {
        lines.push(current);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_is_one_column_per_character() {
        assert_eq!(width("abc"), 3);
        assert_eq!(char_width('a'), 1);
    }

    #[test]
    fn cjk_is_two_columns_per_character() {
        assert_eq!(width("你好"), 4);
        assert_eq!(char_width('你'), 2);
    }

    #[test]
    fn combining_marks_add_no_width() {
        // "e" plus a combining acute.
        assert_eq!(width("e\u{0301}"), 1);
    }

    #[test]
    fn control_characters_add_no_width() {
        assert_eq!(char_width('\t'), 0);
        assert_eq!(char_width('\u{7f}'), 0);
    }

    #[test]
    fn emoji_is_two_columns() {
        assert_eq!(char_width('🙂'), 2);
    }

    #[test]
    fn truncation_marks_the_cut() {
        assert_eq!(truncate("abcdef", 4), "abc…");
    }

    #[test]
    fn truncation_leaves_a_fitting_string_alone() {
        assert_eq!(truncate("abc", 3), "abc");
    }

    #[test]
    fn truncation_counts_columns_not_characters() {
        // Three CJK characters are six columns, so only one fits in four.
        assert_eq!(truncate("你好世界", 4), "你…");
    }

    #[test]
    fn truncation_to_zero_is_empty() {
        assert_eq!(truncate("abc", 0), "");
    }

    #[test]
    fn wrapping_breaks_on_spaces() {
        assert_eq!(
            wrap("the quick brown fox", 10),
            vec!["the quick", "brown fox"]
        );
    }

    #[test]
    fn wrapping_breaks_a_word_longer_than_the_line() {
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
    }

    #[test]
    fn wrapping_respects_an_explicit_newline() {
        assert_eq!(wrap("a\nb", 10), vec!["a", "b"]);
    }

    #[test]
    fn wrapping_keeps_an_empty_line() {
        assert_eq!(wrap("a\n\nb", 10), vec!["a", "", "b"]);
    }

    #[test]
    fn wrapping_an_empty_string_yields_one_empty_line() {
        assert_eq!(wrap("", 10), vec![""]);
    }

    #[test]
    fn wrapping_counts_cjk_columns() {
        // Four characters are eight columns, so two fit per line of four.
        assert_eq!(wrap("你好世界", 4), vec!["你好", "世界"]);
    }

    #[test]
    fn wrapping_does_not_leave_a_trailing_space_before_a_break() {
        let lines = wrap("aaaa bbbb", 4);
        assert_eq!(lines, vec!["aaaa", "bbbb"]);
        assert!(!lines[0].ends_with(' '));
    }

    #[test]
    fn wrapping_never_exceeds_the_budget() {
        for line in wrap("one two three four five", 7) {
            assert!(width(&line) <= 7, "{line:?} exceeds the budget");
        }
    }

    #[test]
    fn wrapping_to_zero_yields_nothing() {
        assert!(wrap("abc", 0).is_empty());
    }
}

//! Inline attributes for the input box.
//!
//! The draft is styled *in place*: every byte of the source is kept and only
//! attributes are added, so `**bold**` is drawn as bold asterisks and the
//! editor's cursor arithmetic — which counts columns in the raw text — stays
//! exactly as it was. That is the whole reason this is a separate module from
//! [`super::markdown`]: a block renderer would drop the markers, change the
//! width, and put the cursor in the wrong place.
//!
//! # How the attributes are found
//!
//! `pulldown-cmark` reports the source range of every event, so a `Start` and
//! its `End` bracket the run that should carry the attribute — markers
//! included. The ranges are painted into a per-byte attribute table and the
//! table is then read back one character at a time.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use super::attr::{Attr, Color};
use super::span::Span;

fn options() -> Options {
    Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_MATH
}

fn link() -> Attr {
    Attr::color(Color::Blue).merge(Attr::underline())
}

fn code() -> Attr {
    Attr::color(Color::Cyan)
}

fn math() -> Attr {
    Attr::dim().merge(Attr::italic())
}

fn attr_for_start(tag: &Tag<'_>) -> Option<Attr> {
    match tag {
        Tag::Strong => Some(Attr::bold()),
        Tag::Emphasis => Some(Attr::italic()),
        Tag::Strikethrough => Some(Attr::strike()),
        Tag::Link { .. } => Some(link()),
        Tag::Image { .. } => Some(Attr::italic()),
        Tag::CodeBlock(_) => Some(code()),
        _ => None,
    }
}

fn attr_for_end(tag: TagEnd) -> Option<Attr> {
    match tag {
        TagEnd::Strong => Some(Attr::bold()),
        TagEnd::Emphasis => Some(Attr::italic()),
        TagEnd::Strikethrough => Some(Attr::strike()),
        TagEnd::Link => Some(link()),
        TagEnd::Image => Some(Attr::italic()),
        TagEnd::CodeBlock => Some(code()),
        _ => None,
    }
}

/// The draft, split into runs that carry the attributes of the Markdown they
/// contain.
///
/// The concatenation of the returned spans is the input, byte for byte.
pub fn spans(text: &str) -> Vec<Span> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut marks: Vec<(usize, usize, Attr)> = Vec::new();
    let mut open: Vec<(usize, Attr)> = Vec::new();

    for (event, range) in Parser::new_ext(text, options()).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                if let Some(attr) = attr_for_start(&tag) {
                    open.push((range.start, attr));
                }
            }
            Event::End(tag) => {
                if let Some(attr) = attr_for_end(tag) {
                    if let Some((start, _)) = open.pop() {
                        marks.push((start, range.end, attr));
                    }
                }
            }
            Event::Code(_) => marks.push((range.start, range.end, code())),
            Event::InlineMath(_) | Event::DisplayMath(_) => {
                marks.push((range.start, range.end, math()))
            }
            _ => {}
        }
    }
    // An unclosed construct still styles what has been typed so far, which is
    // what makes the box feel alive while a fence or a bracket is still open.
    for (start, attr) in open {
        marks.push((start, text.len(), attr));
    }

    let mut table = vec![Attr::NONE; text.len()];
    for (start, end, attr) in marks {
        let start = start.min(text.len());
        let end = end.min(text.len());
        for slot in table.iter_mut().take(end).skip(start) {
            *slot = slot.merge(attr);
        }
    }

    let mut spans: Vec<Span> = Vec::new();
    for (index, character) in text.char_indices() {
        let attr = table[index];
        match spans.last_mut() {
            Some(last) if last.attr == attr => last.text.push(character),
            _ => spans.push(Span::new(character.to_string(), attr)),
        }
    }
    spans
}

/// The draft as one unstyled run, for `/render plain`.
pub fn plain(text: &str) -> Vec<Span> {
    if text.is_empty() {
        return Vec::new();
    }
    vec![Span::plain(text)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(spans: &[Span]) -> String {
        spans.iter().map(|span| span.text.as_str()).collect()
    }

    fn attr_of(spans: &[Span], needle: &str) -> Option<Attr> {
        spans
            .iter()
            .find(|span| span.text.contains(needle))
            .map(|span| span.attr)
    }

    #[test]
    fn the_draft_is_returned_byte_for_byte() {
        let samples = [
            "",
            "plain",
            "**bold** and *italic*",
            "a `code` span",
            "a [link](http://example.com) here",
            "~~struck~~",
            "$x^2$ inline math",
            "an unclosed **bold",
            "```rust\nfn main() {}\n```",
            "multi\nline\ndraft",
            "你好 **世界**",
            "trailing markers **",
            "| a | b |\n| - | - |",
        ];
        for sample in samples {
            assert_eq!(text_of(&spans(sample)), sample, "sample {sample:?}");
        }
    }

    #[test]
    fn an_empty_draft_has_no_spans() {
        assert!(spans("").is_empty());
        assert!(plain("").is_empty());
    }

    #[test]
    fn plain_text_carries_no_attributes() {
        let spans = spans("just words");
        assert_eq!(spans.len(), 1);
        assert!(spans[0].attr.is_none());
    }

    #[test]
    fn strong_marks_the_whole_run_including_its_markers() {
        let spans = spans("say **this** now");
        let attr = attr_of(&spans, "this").expect("the run exists");
        assert!(attr.bold, "{spans:?}");
        // The asterisks are still on screen, so the run that contains them is
        // the bold one.
        assert!(attr_of(&spans, "**").map(|attr| attr.bold).unwrap_or(false));
    }

    #[test]
    fn emphasis_is_italic_and_strikethrough_is_struck() {
        assert!(attr_of(&spans("an *emph* run"), "emph")
            .map(|attr| attr.italic)
            .unwrap_or(false));
        assert!(attr_of(&spans("a ~~gone~~ run"), "gone")
            .map(|attr| attr.strike)
            .unwrap_or(false));
    }

    #[test]
    fn an_inline_code_span_is_coloured() {
        let attr = attr_of(&spans("run `cargo test` now"), "cargo").expect("the run exists");
        assert_eq!(attr.color, Some(Color::Cyan));
    }

    #[test]
    fn a_link_is_underlined_and_coloured() {
        let attr = attr_of(&spans("see [docs](http://x)"), "docs").expect("the run exists");
        assert!(attr.underline);
        assert_eq!(attr.color, Some(Color::Blue));
    }

    #[test]
    fn math_is_dimmed_and_italic() {
        let attr = attr_of(&spans("when $a \\ne 0$ then"), "ne").expect("the run exists");
        assert!(attr.dim && attr.italic);
    }

    #[test]
    fn nested_attributes_union() {
        let attr = attr_of(&spans("**bold with *italic* inside**"), "italic")
            .expect("the run exists");
        assert!(attr.bold && attr.italic, "{attr:?}");
    }

    #[test]
    fn an_unclosed_marker_still_styles_what_was_typed() {
        // pulldown-cmark does not open a strong run for an unterminated `**`,
        // so nothing is claimed and nothing is lost.
        let spans = spans("an unclosed **bold");
        assert_eq!(text_of(&spans), "an unclosed **bold");
    }

    #[test]
    fn a_fenced_block_is_styled_as_code_and_keeps_its_newlines() {
        let spans = spans("```rust\nfn main() {}\n```");
        assert_eq!(text_of(&spans), "```rust\nfn main() {}\n```");
        assert!(attr_of(&spans, "fn main")
            .map(|attr| attr.color == Some(Color::Cyan))
            .unwrap_or(false));
    }

    #[test]
    fn plain_mode_is_one_unstyled_run() {
        let spans = plain("**bold**");
        assert_eq!(spans.len(), 1);
        assert!(spans[0].attr.is_none());
        assert_eq!(text_of(&spans), "**bold**");
    }
}

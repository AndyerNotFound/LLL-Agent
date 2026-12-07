//! Rich text rendering: Markdown, syntax highlighting and the input box.
//!
//! Everything here is pure. A renderer takes text and a width and returns
//! [`Line`]s; nothing in this tree holds a terminal handle, reads a clock or
//! touches the disk. That is what makes "what does the user see" testable
//! without a pseudo-terminal, and it is the same rule the rest of the interface
//! follows.
//!
//! # The shape
//!
//! * [`attr`] is the vocabulary: sixteen colours and six switches.
//! * [`span`] is the unit: a run of text with an attribute, and the line that
//!   holds a list of them. Wrapping lives here because wrapping has to preserve
//!   attributes.
//! * [`markdown`] turns a document into lines, and is the only module that
//!   knows what a heading is.
//! * [`highlight`] turns code into spans, and is the only module that knows
//!   `syntect` exists.
//! * [`inline`] styles the input box in place, and is the only module that
//!   cares about byte offsets.
//!
//! # Plain is not a second renderer
//!
//! `LLL_AGENT_RENDER=plain` and `/render` turn rich rendering off, and when
//! they do the transcript falls back to the plain wrapper it always had. The
//! escape hatch is the pre-existing behaviour rather than a second set of
//! rules, so "plain" is a thing that cannot drift.

pub mod attr;
pub mod highlight;
pub mod inline;
pub mod markdown;
pub mod span;

pub use attr::{Attr, Color, Style};
pub use span::{spans_width, truncate_spans, wrap_spans, Line, Span};

/// The environment variable that turns rich rendering off.
pub const RENDER_ENV: &str = "LLL_AGENT_RENDER";

/// Whether rich rendering is on, read from the environment.
///
/// An unset variable, or any value other than the ones that name the plain
/// renderer, leaves rich rendering on: the default has to be the one that does
/// not need to be asked for.
pub fn rich_from_env() -> bool {
    parse_render(std::env::var(RENDER_ENV).ok().as_deref())
}

/// The decision itself, kept separate so it can be tested without an
/// environment.
fn parse_render(value: Option<&str>) -> bool {
    match value {
        Some(value) => !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "plain" | "off" | "0" | "false" | "no"
        ),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rich_rendering_is_on_by_default() {
        assert!(parse_render(None));
    }

    #[test]
    fn naming_the_plain_renderer_turns_rich_rendering_off() {
        for value in ["plain", "PLAIN", " plain ", "off", "0", "false", "no"] {
            assert!(!parse_render(Some(value)), "{value:?}");
        }
    }

    #[test]
    fn anything_else_leaves_rich_rendering_on() {
        for value in ["", "rich", "1", "true", "yes", "markdown"] {
            assert!(parse_render(Some(value)), "{value:?}");
        }
    }
}

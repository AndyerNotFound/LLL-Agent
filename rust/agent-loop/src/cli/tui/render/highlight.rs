//! Syntax highlighting, and the guess of what language a blob of text is in.
//!
//! `syntect` does the tokenising; this module decides what to do with the
//! result. Two decisions matter:
//!
//! * **The theme is quantised to sixteen colours.** A Sublime theme is
//!   truecolour, and emitting it verbatim would override the palette the user
//!   chose and turn to noise on a terminal that maps the codes differently. The
//!   nearest ANSI colour keeps the user's theme in charge of what "red" means.
//! * **The syntax set is loaded once.** Unpacking the bundled grammars costs
//!   tens of milliseconds, which is fine at startup and not fine per frame.
//!
//! Nothing here knows about the transcript: it takes text and a token and
//! returns spans, one vector per line.

use std::sync::OnceLock;

use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Style as SyntaxStyle, Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

use super::attr::{Attr, Color};
use super::span::Span;

/// The bundled theme the quantiser reads its colours from.
///
/// A dark theme, because the interface is drawn on a terminal background that is
/// dark far more often than not, and because the sixteen-colour mapping of a
/// light theme is mostly bright colours that vanish on white.
const THEME: &str = "base16-ocean.dark";

/// The sixteen ANSI colours, as the xterm defaults.
///
/// These are only used to decide which ANSI slot a theme colour is closest to;
/// what that slot looks like is the terminal's business, not ours.
const PALETTE: [(u8, u8, u8); 16] = [
    (0, 0, 0),
    (170, 0, 0),
    (0, 170, 0),
    (170, 85, 0),
    (0, 0, 170),
    (170, 0, 170),
    (0, 170, 170),
    (170, 170, 170),
    (85, 85, 85),
    (255, 85, 85),
    (85, 255, 85),
    (255, 255, 85),
    (85, 85, 255),
    (255, 85, 255),
    (85, 255, 255),
    (255, 255, 255),
];

/// Fence names the bundled grammars do not know, mapped to one they do.
///
/// `syntect`'s default package set is Sublime's, which has no TypeScript
/// grammar; the aliases keep a ` ```ts ` fence from falling back to plain text
/// when the JavaScript grammar would have been right.
const ALIASES: &[(&str, &str)] = &[
    ("ts", "js"),
    ("tsx", "js"),
    ("typescript", "js"),
    ("jsx", "js"),
    ("mjs", "js"),
    ("cjs", "js"),
    ("jsonc", "json"),
    ("json5", "json"),
    ("shell", "sh"),
    ("console", "sh"),
    ("zsh", "sh"),
    ("bash", "sh"),
    ("powershell", "sh"),
    ("ps1", "sh"),
    ("csharp", "cs"),
    ("c#", "cs"),
    ("c++", "cpp"),
    ("golang", "go"),
    ("py3", "py"),
    ("python3", "py"),
    ("yml", "yaml"),
    ("objc", "m"),
    ("html5", "html"),
    ("svg", "xml"),
    ("text", "txt"),
    ("plaintext", "txt"),
];

fn syntax_set() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn theme_set() -> &'static ThemeSet {
    static SET: OnceLock<ThemeSet> = OnceLock::new();
    SET.get_or_init(ThemeSet::load_defaults)
}

fn theme() -> Option<&'static Theme> {
    theme_set().themes.get(THEME)
}

/// The grammar for a token, falling back to the first line and then to text.
///
/// The first-line fallback is what makes a tool's output highlight when the
/// tool reported no path: a `#!/usr/bin/env python` line is a better signal than
/// any extension.
pub fn resolve(token: Option<&str>, first_line: Option<&str>) -> &'static SyntaxReference {
    let set = syntax_set();
    if let Some(token) = token {
        let token = token.trim();
        if !token.is_empty() {
            let mapped = ALIASES
                .iter()
                .find(|(alias, _)| alias.eq_ignore_ascii_case(token))
                .map(|(_, mapped)| *mapped)
                .unwrap_or(token);
            if let Some(syntax) = set
                .find_syntax_by_token(mapped)
                .or_else(|| set.find_syntax_by_extension(mapped))
            {
                if syntax.name != "Plain Text" {
                    return syntax;
                }
            }
        }
    }
    if let Some(line) = first_line {
        if let Some(syntax) = set.find_syntax_by_first_line(line) {
            return syntax;
        }
    }
    set.find_syntax_plain_text()
}

/// Highlight `text`, one vector of spans per line.
///
/// An unknown token, a missing theme or a grammar that refuses a line all fall
/// back to unstyled text: highlighting is a nicety, and a tool result must
/// never be lost because a grammar disagreed with it.
pub fn highlight(text: &str, token: Option<&str>) -> Vec<Vec<Span>> {
    let Some(theme) = theme() else {
        return plain_lines(text);
    };
    let set = syntax_set();
    let syntax = resolve(token, text.lines().next());
    let mut highlighter = HighlightLines::new(syntax, theme);
    let mut out = Vec::new();
    for line in LinesWithEndings::from(text) {
        let spans = match highlighter.highlight_line(line, set) {
            Ok(ranges) => {
                let mut spans: Vec<Span> = Vec::new();
                for (style, piece) in ranges {
                    push_piece(&mut spans, piece, to_attr(style));
                }
                spans
            }
            Err(_) => vec![Span::plain(strip_newline(line))],
        };
        out.push(spans);
    }
    if out.is_empty() {
        out.push(Vec::new());
    }
    out
}

/// One unstyled line per line of `text`.
pub fn plain_lines(text: &str) -> Vec<Vec<Span>> {
    let mut out: Vec<Vec<Span>> = Vec::new();
    for line in LinesWithEndings::from(text) {
        out.push(vec![Span::plain(strip_newline(line))]);
    }
    if out.is_empty() {
        out.push(Vec::new());
    }
    out
}

fn strip_newline(line: &str) -> &str {
    line.trim_end_matches(|character| character == '\n' || character == '\r')
}

fn push_piece(spans: &mut Vec<Span>, piece: &str, attr: Attr) {
    let piece = strip_newline(piece);
    if piece.is_empty() {
        return;
    }
    match spans.last_mut() {
        Some(last) if last.attr == attr => last.text.push_str(piece),
        _ => spans.push(Span::new(piece, attr)),
    }
}

fn to_attr(style: SyntaxStyle) -> Attr {
    Attr {
        bold: style.font_style.contains(FontStyle::BOLD),
        dim: false,
        italic: style.font_style.contains(FontStyle::ITALIC),
        underline: style.font_style.contains(FontStyle::UNDERLINE),
        strike: false,
        reverse: false,
        color: Some(nearest(
            style.foreground.r,
            style.foreground.g,
            style.foreground.b,
        )),
    }
}

/// The ANSI slot closest to an RGB colour.
fn nearest(red: u8, green: u8, blue: u8) -> Color {
    let mut best = 0;
    let mut best_distance = u32::MAX;
    for (index, (palette_red, palette_green, palette_blue)) in PALETTE.iter().enumerate() {
        let red = i32::from(red) - i32::from(*palette_red);
        let green = i32::from(green) - i32::from(*palette_green);
        let blue = i32::from(blue) - i32::from(*palette_blue);
        let distance = (red * red + green * green + blue * blue) as u32;
        if distance < best_distance {
            best_distance = distance;
            best = index;
        }
    }
    Color::from_index(best)
}

/// The extension of a path, when it has one that could name a grammar.
pub fn token_from_path(path: &str) -> Option<String> {
    let name = path.rsplit('/').next()?;
    let (_, extension) = name.rsplit_once('.')?;
    if extension.is_empty()
        || extension.len() > 8
        || !extension
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(extension.to_owned())
}

/// The extension named by a tool's arguments, when the arguments carry a path.
///
/// The arguments are the model's JSON, compacted to one line. Rather than parse
/// them — a tool that is not ours may send anything — every quoted string is
/// tried as a path, and the first one with a plausible extension wins. A
/// `read_file` call on `src/main.rs` is then highlighted as Rust without the
/// interface knowing anything about that tool.
pub fn token_from_arguments(arguments: &str) -> Option<String> {
    let mut rest = arguments;
    while let Some(start) = rest.find('"') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('"') else {
            break;
        };
        let value = &after[..end];
        if let Some(token) = token_from_path(value) {
            return Some(token);
        }
        rest = &after[end + 1..];
    }
    None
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

    #[test]
    fn an_unknown_token_falls_back_to_plain_text() {
        let syntax = resolve(Some("definitely-not-a-language"), None);
        assert_eq!(syntax.name, "Plain Text");
    }

    #[test]
    fn a_known_extension_resolves_to_its_grammar() {
        let syntax = resolve(Some("rs"), None);
        assert_eq!(syntax.name, "Rust");
    }

    #[test]
    fn an_alias_resolves_to_the_grammar_it_stands_for() {
        // The bundled set has no TypeScript grammar, so `ts` must land on
        // JavaScript rather than on plain text. The exact display name of the
        // shell grammar is Sublime's, not ours, so only the fallback matters.
        assert_eq!(resolve(Some("ts"), None).name, "JavaScript");
        assert_ne!(resolve(Some("shell"), None).name, "Plain Text");
        assert_ne!(resolve(Some("c++"), None).name, "Plain Text");
    }

    #[test]
    fn a_token_is_matched_without_regard_to_case() {
        assert_eq!(resolve(Some("RS"), None).name, "Rust");
        assert_eq!(resolve(Some("  rs  "), None).name, "Rust");
    }

    #[test]
    fn a_shebang_wins_when_there_is_no_token() {
        let syntax = resolve(None, Some("#!/usr/bin/env python"));
        assert_eq!(syntax.name, "Python");
    }

    #[test]
    fn a_token_beats_a_shebang() {
        let syntax = resolve(Some("rs"), Some("#!/usr/bin/env python"));
        assert_eq!(syntax.name, "Rust");
    }

    #[test]
    fn highlighting_keeps_every_line_of_the_text() {
        let text = "fn main() {\n    println!(\"hi\");\n}\n";
        let lines = highlight(text, Some("rs"));
        assert_eq!(lines.len(), 3);
        assert_eq!(text_of(&lines), vec!["fn main() {", "    println!(\"hi\");", "}"]);
    }

    #[test]
    fn highlighting_produces_more_than_one_span_for_real_code() {
        let lines = highlight("let x = 1;\n", Some("rs"));
        assert!(
            lines[0].len() > 1,
            "a keyword and a literal should not share one run: {:?}",
            lines[0]
        );
    }

    #[test]
    fn highlighting_never_loses_characters() {
        for text in ["", "plain text\n", "a\n\nb", "  indented  \n"] {
            let highlighted = text_of(&highlight(text, Some("rs")));
            let plain = text_of(&plain_lines(text));
            assert_eq!(highlighted, plain, "text {text:?}");
        }
    }

    #[test]
    fn highlighting_never_panics_on_a_language_it_does_not_know() {
        let lines = highlight("some text\n", Some("not-a-language"));
        assert_eq!(text_of(&lines), vec!["some text"]);
    }

    #[test]
    fn a_colour_is_quantised_to_the_sixteen_colour_palette() {
        assert_eq!(nearest(0, 0, 0), Color::Black);
        assert_eq!(nearest(255, 255, 255), Color::BrightWhite);
        assert_eq!(nearest(170, 0, 0), Color::Red);
        assert_eq!(nearest(0, 170, 170), Color::Cyan);
    }

    #[test]
    fn a_path_token_is_its_extension() {
        assert_eq!(token_from_path("src/main.rs").as_deref(), Some("rs"));
        assert_eq!(token_from_path("Cargo.toml").as_deref(), Some("toml"));
        assert_eq!(token_from_path("/a/b/c.tar.gz").as_deref(), Some("gz"));
    }

    #[test]
    fn a_path_without_a_usable_extension_has_no_token() {
        assert_eq!(token_from_path("Makefile"), None);
        assert_eq!(token_from_path("a.b/c"), None);
        assert_eq!(token_from_path("trailing."), None);
        assert_eq!(token_from_path("weird.na me"), None);
        assert_eq!(token_from_path("toolong.extension"), None);
    }

    #[test]
    fn a_tool_call_names_the_language_of_the_file_it_touches() {
        assert_eq!(
            token_from_arguments("{ \"path\": \"/a/main.rs\" }").as_deref(),
            Some("rs")
        );
        assert_eq!(
            token_from_arguments("{\"file_path\":\"src/app.ts\"}").as_deref(),
            Some("ts")
        );
        assert_eq!(token_from_arguments("{\"command\":\"ls -la\"}"), None);
        assert_eq!(token_from_arguments(""), None);
        assert_eq!(token_from_arguments("{\"path\": \""), None);
    }
}

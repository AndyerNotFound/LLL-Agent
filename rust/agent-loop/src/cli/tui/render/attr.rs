//! Attributes: the vocabulary the renderer paints with.
//!
//! A terminal cell carries a handful of independent switches — bold, dim,
//! italic, underline, strikethrough, reverse video — and one foreground
//! colour. That is the whole of what this module models, and nothing here
//! knows about escape sequences beyond the one function that emits them.
//!
//! # Why sixteen colours
//!
//! A 256-colour or truecolour palette would look better on the developer's own
//! terminal and worse everywhere else: it overrides the palette the user chose,
//! and a phone terminal that maps `38;5;141` to something unexpected turns
//! syntax highlighting into noise. Sixteen colours are what every terminal
//! since the VT100 agrees on, and the user's own theme stays in charge of what
//! "red" means.

/// One of the sixteen ANSI foreground colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    White,
    BrightBlack,
    BrightRed,
    BrightGreen,
    BrightYellow,
    BrightBlue,
    BrightMagenta,
    BrightCyan,
    BrightWhite,
}

impl Color {
    /// The SGR parameter that selects this colour as a foreground.
    pub fn sgr(self) -> &'static str {
        match self {
            Self::Black => "30",
            Self::Red => "31",
            Self::Green => "32",
            Self::Yellow => "33",
            Self::Blue => "34",
            Self::Magenta => "35",
            Self::Cyan => "36",
            Self::White => "37",
            Self::BrightBlack => "90",
            Self::BrightRed => "91",
            Self::BrightGreen => "92",
            Self::BrightYellow => "93",
            Self::BrightBlue => "94",
            Self::BrightMagenta => "95",
            Self::BrightCyan => "96",
            Self::BrightWhite => "97",
        }
    }

    /// The colour at an index into the sixteen-colour palette.
    pub fn from_index(index: usize) -> Self {
        match index {
            0 => Self::Black,
            1 => Self::Red,
            2 => Self::Green,
            3 => Self::Yellow,
            4 => Self::Blue,
            5 => Self::Magenta,
            6 => Self::Cyan,
            7 => Self::White,
            8 => Self::BrightBlack,
            9 => Self::BrightRed,
            10 => Self::BrightGreen,
            11 => Self::BrightYellow,
            12 => Self::BrightBlue,
            13 => Self::BrightMagenta,
            14 => Self::BrightCyan,
            _ => Self::BrightWhite,
        }
    }
}

/// The switches on a run of text.
///
/// `Default` is the unstyled terminal, which is what the assistant's prose is:
/// colouring every line would make the user's own messages compete with the
/// answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attr {
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub reverse: bool,
    pub color: Option<Color>,
}

impl Attr {
    /// Nothing switched on.
    pub const NONE: Self = Self {
        bold: false,
        dim: false,
        italic: false,
        underline: false,
        strike: false,
        reverse: false,
        color: None,
    };

    pub fn new() -> Self {
        Self::NONE
    }

    pub fn bold() -> Self {
        Self {
            bold: true,
            ..Self::NONE
        }
    }

    pub fn dim() -> Self {
        Self {
            dim: true,
            ..Self::NONE
        }
    }

    pub fn italic() -> Self {
        Self {
            italic: true,
            ..Self::NONE
        }
    }

    pub fn underline() -> Self {
        Self {
            underline: true,
            ..Self::NONE
        }
    }

    pub fn strike() -> Self {
        Self {
            strike: true,
            ..Self::NONE
        }
    }

    pub fn reverse() -> Self {
        Self {
            reverse: true,
            ..Self::NONE
        }
    }

    pub fn color(color: Color) -> Self {
        Self {
            color: Some(color),
            ..Self::NONE
        }
    }

    /// Whether this attribute would change nothing at all.
    pub fn is_none(self) -> bool {
        !self.bold
            && !self.dim
            && !self.italic
            && !self.underline
            && !self.strike
            && !self.reverse
            && self.color.is_none()
    }

    /// The union of two attributes; the right-hand colour wins.
    ///
    /// This is how a line style and an inline span combine: `Reasoning` says
    /// "dim and italic", a `**bold**` span inside it says "bold", and the run is
    /// drawn with all three.
    pub fn merge(self, other: Self) -> Self {
        Self {
            bold: self.bold || other.bold,
            dim: self.dim || other.dim,
            italic: self.italic || other.italic,
            underline: self.underline || other.underline,
            strike: self.strike || other.strike,
            reverse: self.reverse || other.reverse,
            color: match other.color {
                Some(color) => Some(color),
                None => self.color,
            },
        }
    }

    /// The escape sequence that switches this attribute on, or `""`.
    pub fn sgr(self) -> String {
        if self.is_none() {
            return String::new();
        }
        let mut parameters: Vec<&'static str> = Vec::new();
        if self.bold {
            parameters.push("1");
        }
        if self.dim {
            parameters.push("2");
        }
        if self.italic {
            parameters.push("3");
        }
        if self.underline {
            parameters.push("4");
        }
        if self.reverse {
            parameters.push("7");
        }
        if self.strike {
            parameters.push("9");
        }
        let mut out = String::from("\x1b[");
        out.push_str(&parameters.join(";"));
        if let Some(color) = self.color {
            if !parameters.is_empty() {
                out.push(';');
            }
            out.push_str(color.sgr());
        }
        out.push('m');
        out
    }
}

/// How a line is drawn.
///
/// A line style is the *floor* every span on that line inherits, which is what
/// keeps a quoted reasoning block dim even where it contains a highlighted code
/// block. The variants are unchanged from the plain renderer: rich rendering
/// adds spans inside a line, it does not invent new kinds of line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// The user's own message.
    User,
    /// Assistant prose.
    Assistant,
    /// Assistant reasoning, drawn dimmed and italic.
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

impl Style {
    /// The attribute every span on a line of this style inherits.
    ///
    /// `ToolOutput` is deliberately bare: in rich mode its spans carry the
    /// syntax colours, and a dim floor under them would wash every token out to
    /// the same grey. The plain renderer sets the dim itself.
    pub fn attr(self) -> Attr {
        match self {
            Self::User => Attr::bold().merge(Attr::color(Color::Cyan)),
            Self::Assistant => Attr::NONE,
            Self::Reasoning => Attr::dim().merge(Attr::italic()),
            Self::Tool => Attr::color(Color::Yellow),
            Self::ToolOutput => Attr::NONE,
            Self::Notice => Attr::color(Color::Magenta),
            Self::Error => Attr::bold().merge(Attr::color(Color::Red)),
            // Chrome is dim; content is bright. That is the whole hierarchy, and
            // it works in a sixteen-colour terminal without asking for a palette.
            Self::Header => Attr::dim(),
            Self::Panel => Attr::dim(),
            Self::PanelTitle => Attr::dim().merge(Attr::color(Color::White)),
            // Reverse video marks the row Tab would take, and reads as a
            // selection even on a terminal whose colours are all the same shade.
            Self::PanelSelected => Attr::reverse(),
            Self::ReportTitle => Attr::bold().merge(Attr::color(Color::Cyan)),
            Self::ReportBody => Attr::dim(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_attribute_is_the_unstyled_terminal() {
        assert_eq!(Attr::default(), Attr::NONE);
        assert!(Attr::NONE.is_none());
        assert_eq!(Attr::NONE.sgr(), "");
    }

    #[test]
    fn every_attribute_emits_one_sequence() {
        for attr in [
            Attr::bold(),
            Attr::dim(),
            Attr::italic(),
            Attr::underline(),
            Attr::strike(),
            Attr::reverse(),
            Attr::color(Color::Red),
            Attr::bold().merge(Attr::color(Color::BrightCyan)),
        ] {
            let sequence = attr.sgr();
            assert!(sequence.starts_with("\x1b["), "{attr:?} -> {sequence}");
            assert!(sequence.ends_with('m'), "{attr:?} -> {sequence}");
            assert!(!attr.is_none());
        }
    }

    #[test]
    fn merging_unions_the_switches_and_keeps_the_right_hand_colour() {
        let merged = Attr::dim().merge(Attr::italic());
        assert!(merged.dim && merged.italic && !merged.bold);
        let coloured = Attr::color(Color::Red).merge(Attr::color(Color::Blue));
        assert_eq!(coloured.color, Some(Color::Blue));
        let inherited = Attr::color(Color::Red).merge(Attr::bold());
        assert_eq!(inherited.color, Some(Color::Red));
        assert!(inherited.bold);
    }

    #[test]
    fn merging_with_nothing_changes_nothing() {
        for attr in [Attr::bold(), Attr::color(Color::Green), Attr::NONE] {
            assert_eq!(attr.merge(Attr::NONE), attr);
            assert_eq!(Attr::NONE.merge(attr), attr);
        }
    }

    #[test]
    fn a_colour_alone_is_a_bare_foreground_code() {
        assert_eq!(Attr::color(Color::Red).sgr(), "\x1b[31m");
        assert_eq!(Attr::color(Color::BrightBlack).sgr(), "\x1b[90m");
    }

    #[test]
    fn every_style_round_trips_through_its_attribute() {
        for style in [
            Style::User,
            Style::Assistant,
            Style::Reasoning,
            Style::Tool,
            Style::ToolOutput,
            Style::Notice,
            Style::Error,
            Style::Header,
            Style::Panel,
            Style::PanelSelected,
            Style::PanelTitle,
            Style::ReportTitle,
            Style::ReportBody,
        ] {
            // A style that claims to be visible must be, and the two bare ones
            // must stay bare: colouring the assistant's prose would make the
            // user's own messages compete with the answer, and a tool's
            // highlighted output carries its own colours.
            let attr = style.attr();
            assert_eq!(
                attr.is_none(),
                matches!(style, Style::Assistant | Style::ToolOutput),
                "{style:?}"
            );
            assert_eq!(attr.is_none(), attr.sgr().is_empty(), "{style:?}");
        }
    }

    #[test]
    fn reasoning_is_dimmed_and_italic() {
        let attr = Style::Reasoning.attr();
        assert!(attr.dim, "half-transparent is as close as a terminal gets");
        assert!(attr.italic);
    }

    #[test]
    fn the_palette_index_is_stable() {
        assert_eq!(Color::from_index(0), Color::Black);
        assert_eq!(Color::from_index(7), Color::White);
        assert_eq!(Color::from_index(8), Color::BrightBlack);
        assert_eq!(Color::from_index(15), Color::BrightWhite);
        // Out of range is clamped rather than panicking: a quantiser bug must
        // not take the interface down.
        assert_eq!(Color::from_index(99), Color::BrightWhite);
    }
}

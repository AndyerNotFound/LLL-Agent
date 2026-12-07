//! Terminal control: raw mode, size, and the drawing primitives.
//!
//! This is the only module in the TUI that talks to the operating system, and it
//! is kept as small as the job allows. Everything it exposes is either a single
//! escape sequence or a single `libc` call.
//!
//! # Why not a terminal library
//!
//! A crate such as `crossterm` or `ratatui` would bring a dependency tree, a
//! minimum Rust version and a platform matrix that this program does not need:
//! the interface is one scrolling log plus one input line. `libc` is already a
//! pinned dependency of this crate for the process-group kill, so the whole of
//! raw mode is four `libc` calls.
//!
//! # Restoring on panic
//!
//! Raw mode that outlives the process leaves the user with an unusable shell and
//! no echo. [`RawMode`] restores the previous settings in `Drop`, and the
//! `panic` hook is installed before the first byte is drawn, so a panic still
//! ends with a working terminal.

use std::io::{self, Write};

/// How the terminal is left when the program exits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub columns: usize,
    pub rows: usize,
}

impl Size {
    /// A size to assume when the terminal refuses to report one.
    ///
    /// 80×24 is the classic fallback and is always drawable; the alternative is
    /// dividing by zero in the layout code.
    pub const FALLBACK: Self = Self {
        columns: 80,
        rows: 24,
    };

    /// Rows available for conversation, between the header and the bottom block.
    ///
    /// The bottom block is exactly [`INPUT_ROWS`] rows — a border, the visible
    /// input lines and the status line — and the header is [`HEADER_ROWS`] rows.
    /// Getting this wrong in either direction is visible: one row too many
    /// scrolls the alternate screen, which shifts every line and leaves the top
    /// of the log unreachable.
    pub fn transcript_rows(self) -> usize {
        self.rows
            .saturating_sub(HEADER_ROWS + INPUT_ROWS)
            .max(1)
    }
}

/// Rows the title bar occupies.
///
/// One row, always drawn: a header that appears and disappears as the session
/// starts would move the whole log up and down by a line.
pub const HEADER_ROWS: usize = 1;

/// Rows the bottom block occupies: one border, [`VISIBLE_INPUT_LINES`] input
/// lines, and one status line.
pub const INPUT_ROWS: usize = VISIBLE_INPUT_LINES + 2;

/// Input lines the box shows at once.
///
/// A multi-line draft scrolls within the box rather than growing it: a box that
/// resized as you typed would make the conversation jump on every newline.
pub const VISIBLE_INPUT_LINES: usize = 2;

/// Enter the alternate screen and raw mode, restoring both on drop.
pub struct Terminal {
    saved: Saved,
    /// Whether the alternate screen was entered, so it is only left once.
    alternate: bool,
}

struct Saved {
    #[cfg(unix)]
    original: libc::termios,
}

impl Terminal {
    /// Take over the terminal.
    ///
    /// On a platform without a termios implementation this returns an error
    /// instead of pretending: a caller that cannot restore the terminal must not
    /// start drawing.
    pub fn enter() -> io::Result<Self> {
        #[cfg(unix)]
        {
            let original = read_termios()?;
            let mut raw = original;
            // Same flags a line editor needs: no echo, no canonical mode, no
            // signal generation (so Ctrl-C arrives as a byte we can handle
            // ourselves and report to the loop instead of killing it mid-turn).
            raw.c_lflag &= !(libc::ECHO | libc::ICANON | libc::ISIG | libc::IEXTEN);
            raw.c_iflag &= !(libc::IXON | libc::ICRNL | libc::BRKINT | libc::INPCK | libc::ISTRIP);
            raw.c_oflag &= !libc::OPOST;
            raw.c_cc[libc::VMIN] = 1;
            raw.c_cc[libc::VTIME] = 0;
            set_termios(&raw)?;
            let mut terminal = Self {
                saved: Saved { original },
                alternate: false,
            };
            terminal.write(ALT_SCREEN_ENTER)?;
            terminal.alternate = true;
            terminal.write(HIDE_CURSOR)?;
            terminal.flush()?;
            Ok(terminal)
        }
        #[cfg(not(unix))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the interactive interface needs a Unix terminal",
            ))
        }
    }

    /// Current size, or [`Size::FALLBACK`] when the terminal will not say.
    pub fn size(&self) -> Size {
        #[cfg(unix)]
        {
            let mut window = libc::winsize {
                ws_row: 0,
                ws_col: 0,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // SAFETY: TIOCGWINSZ writes into the struct we pass, and the struct
            // is sized exactly as the kernel expects.
            let result = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut window) };
            if result == 0 && window.ws_col > 0 && window.ws_row > 0 {
                return Size {
                    columns: window.ws_col as usize,
                    rows: window.ws_row as usize,
                };
            }
            Size::FALLBACK
        }
        #[cfg(not(unix))]
        {
            Size::FALLBACK
        }
    }

    pub fn write(&mut self, text: &str) -> io::Result<()> {
        let mut out = io::stdout().lock();
        out.write_all(text.as_bytes())
    }

    pub fn flush(&mut self) -> io::Result<()> {
        io::stdout().lock().flush()
    }

    /// Move the cursor to a zero-based row and column.
    pub fn move_to(&mut self, row: usize, column: usize) -> io::Result<()> {
        // Terminal coordinates are one-based.
        self.write(&format!("\x1b[{};{}H", row + 1, column + 1))
    }

    /// Clear from the cursor to the end of the screen.
    pub fn clear_below(&mut self) -> io::Result<()> {
        self.write("\x1b[J")
    }

    pub fn show_cursor(&mut self) -> io::Result<()> {
        self.write(SHOW_CURSOR)
    }

    pub fn hide_cursor(&mut self) -> io::Result<()> {
        self.write(HIDE_CURSOR)
    }

    /// Leave the alternate screen and restore the saved settings.
    ///
    /// Called by `Drop`; calling it twice is harmless.
    pub fn restore(&mut self) {
        if self.alternate {
            let _ = self.write(SHOW_CURSOR);
            let _ = self.write(ALT_SCREEN_LEAVE);
            let _ = self.flush();
            self.alternate = false;
        }
        #[cfg(unix)]
        {
            let _ = set_termios(&self.saved.original);
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.restore();
    }
}

const ALT_SCREEN_ENTER: &str = "\x1b[?1049h";
const ALT_SCREEN_LEAVE: &str = "\x1b[?1049l";
const HIDE_CURSOR: &str = "\x1b[?25l";
const SHOW_CURSOR: &str = "\x1b[?25h";

/// Colour for a style, as an SGR prefix and its reset.
///
/// Sixteen-colour codes only: a terminal without 256-colour support still gets a
/// readable distinction, and a user's own palette is respected.
pub fn style_codes(style: super::transcript::Style) -> (&'static str, &'static str) {
    use super::transcript::Style;
    match style {
        Style::User => ("\x1b[1;36m", RESET),
        Style::Assistant => ("", ""),
        Style::Reasoning => ("\x1b[2m", RESET),
        Style::Tool => ("\x1b[33m", RESET),
        Style::ToolOutput => ("\x1b[2;37m", RESET),
        Style::Notice => ("\x1b[35m", RESET),
        Style::Error => ("\x1b[1;31m", RESET),
        // Chrome is dim; content is bright. That is the whole hierarchy, and it
        // works in a sixteen-colour terminal without asking for a palette.
        Style::Header => ("\x1b[2m", RESET),
        Style::Panel => ("\x1b[2m", RESET),
        Style::PanelTitle => ("\x1b[2;37m", RESET),
        // Reverse video marks the row Tab would take, and reads as a selection
        // even on a terminal whose colours are all the same shade.
        Style::PanelSelected => ("\x1b[7m", RESET),
        Style::ReportTitle => ("\x1b[1;36m", RESET),
        Style::ReportBody => ("\x1b[2m", RESET),
    }
}

const RESET: &str = "\x1b[0m";

#[cfg(unix)]
fn read_termios() -> io::Result<libc::termios> {
    // SAFETY: tcgetattr fills the struct it is given; a zeroed struct is a valid
    // out-parameter because the call overwrites every field on success.
    let mut termios = unsafe { std::mem::zeroed::<libc::termios>() };
    // SAFETY: the descriptor is a constant and the pointer is valid.
    let result = unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut termios) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(termios)
}

#[cfg(unix)]
fn set_termios(termios: &libc::termios) -> io::Result<()> {
    // SAFETY: the struct came from tcgetattr or was derived from one, and the
    // descriptor is a constant.
    let result = unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSADRAIN, termios) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fallback_size_leaves_room_for_the_transcript() {
        assert_eq!(Size::FALLBACK.columns, 80);
        assert_eq!(Size::FALLBACK.rows, 24);
        assert_eq!(
            Size::FALLBACK.transcript_rows(),
            24 - HEADER_ROWS - INPUT_ROWS
        );
    }

    #[test]
    fn the_bottom_block_accounts_for_every_reserved_row() {
        // Border + visible input lines + status. If this drifts, `draw` either
        // scrolls the screen or leaves a gap.
        assert_eq!(INPUT_ROWS, VISIBLE_INPUT_LINES + 2);
    }

    #[test]
    fn the_header_and_the_bottom_block_never_overlap() {
        assert_eq!(HEADER_ROWS, 1);
        let size = Size {
            columns: 80,
            rows: 24,
        };
        assert_eq!(size.transcript_rows() + HEADER_ROWS + INPUT_ROWS, 24);
    }

    #[test]
    fn a_standard_terminal_leaves_a_usable_transcript() {
        let size = Size {
            columns: 80,
            rows: 24,
        };
        assert_eq!(size.transcript_rows(), 24 - HEADER_ROWS - INPUT_ROWS);
        assert!(size.transcript_rows() >= 10);
    }

    #[test]
    fn a_tiny_terminal_still_gets_one_transcript_row() {
        let size = Size {
            columns: 20,
            rows: 2,
        };
        assert_eq!(size.transcript_rows(), 1);
    }

    #[test]
    fn every_style_has_a_matching_reset() {
        use super::super::transcript::Style;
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
            let (prefix, suffix) = style_codes(style);
            assert_eq!(prefix.is_empty(), suffix.is_empty(), "{style:?}");
        }
    }

    #[test]
    fn a_style_prefix_is_always_closed_by_its_reset() {
        use super::super::transcript::Style;
        for style in [Style::User, Style::Tool, Style::Error] {
            let (prefix, suffix) = style_codes(style);
            assert!(!prefix.is_empty(), "{style:?} must be visible");
            assert_eq!(suffix, RESET, "{style:?} must restore the default");
        }
        // The assistant body is unstyled on purpose: colouring every line would
        // make the user's own messages compete with the answer.
        assert_eq!(style_codes(Style::Assistant), ("", ""));
    }
}

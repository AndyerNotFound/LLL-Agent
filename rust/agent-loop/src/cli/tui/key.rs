//! Byte stream to key events.
//!
//! A terminal in raw mode delivers bytes, not keys. This module turns those
//! bytes into the small set of keys a chat interface needs, and it is pure: it
//! takes a byte slice and returns what it recognised plus how many bytes it
//! consumed. The caller keeps the leftover prefix for the next read, which is
//! what makes an escape sequence split across two reads work.
//!
//! # What is deliberately not supported
//!
//! Bracketed paste, mouse reporting and the kitty keyboard protocol are all
//! opt-in terminal modes this program never enables. Decoding them would mean
//! guessing at sequences no user of this tool can produce.

/// One recognised key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    /// Carriage return: the Enter key.
    Enter,
    /// Line feed: Ctrl-J, used for a newline inside the input.
    Newline,
    Backspace,
    Delete,
    /// Tab, which completes and cycles forward.
    Tab,
    /// Shift-Tab, which cycles backwards.
    Backtab,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    /// Ctrl-C.
    Interrupt,
    /// Ctrl-D, which ends input on an empty line.
    Eof,
    /// Ctrl-L, redraw.
    Redraw,
    /// Ctrl-U, clear the input line.
    ClearLine,
}

/// What one decode pass produced.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Decoded {
    pub keys: Vec<Key>,
    /// Bytes consumed from the front of the input.
    ///
    /// Anything past this is an incomplete sequence. The caller keeps it and
    /// re-offers it with the next read; dropping it would lose a keypress that
    /// arrived split across two reads.
    pub consumed: usize,
}

/// Decode as many keys as the input allows.
///
/// An escape sequence that is cut off at the end of the input is **not**
/// consumed: the caller re-offers it with the next read. A bare `Esc` followed
/// by an ordinary character is reported as `Escape` and the character is left
/// for the next pass, because a user pressing Esc then typing is common and
/// terminals do not distinguish the two cases.
pub fn decode(input: &[u8]) -> Decoded {
    let mut keys = Vec::new();
    let mut index = 0;
    while index < input.len() {
        match parse_one(&input[index..]) {
            Parse::Key(key, used) => {
                keys.push(key);
                index += used;
            }
            // The tail is an incomplete sequence: stop and leave it buffered.
            Parse::Incomplete => break,
            // A byte that cannot start a key. Skip it so a stray control byte
            // cannot wedge the reader forever.
            Parse::Skip(used) => index += used,
        }
    }
    Decoded {
        keys,
        consumed: index,
    }
}

enum Parse {
    Key(Key, usize),
    Incomplete,
    Skip(usize),
}

fn parse_one(input: &[u8]) -> Parse {
    match input[0] {
        0x1b => parse_escape(input),
        // A raw-mode terminal sends CR for Enter. LF is Ctrl-J, which the input
        // editor uses for a newline inside the message; conflating the two would
        // make multi-line input impossible to type.
        b'\r' => Parse::Key(Key::Enter, 1),
        b'\n' => Parse::Key(Key::Newline, 1),
        // A raw-mode terminal sends DEL for the backspace key.
        0x7f | 0x08 => Parse::Key(Key::Backspace, 1),
        b'\t' => Parse::Key(Key::Tab, 1),
        0x03 => Parse::Key(Key::Interrupt, 1),
        0x04 => Parse::Key(Key::Eof, 1),
        0x0c => Parse::Key(Key::Redraw, 1),
        0x15 => Parse::Key(Key::ClearLine, 1),
        byte if byte < 0x20 => Parse::Skip(1),
        _ => parse_utf8(input),
    }
}

fn parse_escape(input: &[u8]) -> Parse {
    if input.len() == 1 {
        // A lone ESC may be the start of a sequence that has not arrived yet.
        return Parse::Incomplete;
    }
    match input[1] {
        b'[' => parse_csi(input),
        b'O' => parse_ss3(input),
        // ESC followed by something else: report Esc and leave the rest.
        _ => Parse::Key(Key::Escape, 1),
    }
}

/// Control Sequence Introducer: `ESC [ params final`.
fn parse_csi(input: &[u8]) -> Parse {
    let mut index = 2;
    // Parameters are digits and semicolons; a private marker (`?`, `>`) is also
    // legal here and is consumed so an unsupported sequence is skipped whole.
    while index < input.len() {
        match input[index] {
            b'0'..=b'9' | b';' | b'?' | b'>' | b'!' => index += 1,
            _ => break,
        }
    }
    if index >= input.len() {
        return Parse::Incomplete;
    }
    let params = &input[2..index];
    let final_byte = input[index];
    let used = index + 1;
    let key = match (final_byte, params) {
        (b'A', _) => Key::Up,
        (b'B', _) => Key::Down,
        (b'C', _) => Key::Right,
        (b'D', _) => Key::Left,
        (b'H', _) => Key::Home,
        (b'F', _) => Key::End,
        (b'~', b"1") | (b'~', b"7") => Key::Home,
        (b'~', b"4") | (b'~', b"8") => Key::End,
        // Shift-Tab is `ESC [ Z` everywhere it is supported at all.
        (b'Z', _) => Key::Backtab,
        (b'~', b"3") => Key::Delete,
        (b'~', b"5") => Key::PageUp,
        (b'~', b"6") => Key::PageDown,
        _ => return Parse::Skip(used),
    };
    Parse::Key(key, used)
}

/// Single Shift Three: `ESC O final`, used by some terminals for arrows.
fn parse_ss3(input: &[u8]) -> Parse {
    if input.len() < 3 {
        return Parse::Incomplete;
    }
    let key = match input[2] {
        b'A' => Key::Up,
        b'B' => Key::Down,
        b'C' => Key::Right,
        b'D' => Key::Left,
        b'H' => Key::Home,
        b'F' => Key::End,
        _ => return Parse::Skip(3),
    };
    Parse::Key(key, 3)
}

fn parse_utf8(input: &[u8]) -> Parse {
    let length = match input[0] {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        // A continuation byte with no lead: not a character.
        _ => return Parse::Skip(1),
    };
    if input.len() < length {
        return Parse::Incomplete;
    }
    match std::str::from_utf8(&input[..length]) {
        Ok(text) => match text.chars().next() {
            Some(character) => Parse::Key(Key::Char(character), length),
            None => Parse::Skip(length),
        },
        // A malformed sequence: skip the lead byte so the next one is tried.
        Err(_) => Parse::Skip(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(input: &[u8]) -> Vec<Key> {
        decode(input).keys
    }

    #[test]
    fn plain_ascii_becomes_characters() {
        assert_eq!(keys(b"hi"), vec![Key::Char('h'), Key::Char('i')]);
    }

    #[test]
    fn enter_and_newline_are_distinct() {
        assert_eq!(keys(b"\r"), vec![Key::Enter]);
        assert_eq!(keys(b"\n"), vec![Key::Newline]);
    }

    #[test]
    fn delete_is_recognised_from_both_encodings() {
        assert_eq!(keys(&[0x7f]), vec![Key::Backspace]);
        assert_eq!(keys(&[0x08]), vec![Key::Backspace]);
    }

    #[test]
    fn control_keys_are_named() {
        assert_eq!(keys(&[0x03]), vec![Key::Interrupt]);
        assert_eq!(keys(&[0x04]), vec![Key::Eof]);
        assert_eq!(keys(&[0x0c]), vec![Key::Redraw]);
        assert_eq!(keys(&[0x15]), vec![Key::ClearLine]);
    }

    #[test]
    fn arrows_are_decoded_from_csi() {
        assert_eq!(keys(b"\x1b[A"), vec![Key::Up]);
        assert_eq!(keys(b"\x1b[B"), vec![Key::Down]);
        assert_eq!(keys(b"\x1b[C"), vec![Key::Right]);
        assert_eq!(keys(b"\x1b[D"), vec![Key::Left]);
    }

    #[test]
    fn arrows_are_decoded_from_ss3() {
        assert_eq!(keys(b"\x1bOA"), vec![Key::Up]);
        assert_eq!(keys(b"\x1bOD"), vec![Key::Left]);
    }

    #[test]
    fn home_and_end_come_in_two_shapes() {
        assert_eq!(keys(b"\x1b[H"), vec![Key::Home]);
        assert_eq!(keys(b"\x1b[1~"), vec![Key::Home]);
        assert_eq!(keys(b"\x1b[F"), vec![Key::End]);
        assert_eq!(keys(b"\x1b[4~"), vec![Key::End]);
    }

    #[test]
    fn shift_tab_is_decoded() {
        assert_eq!(keys(b"\x1b[Z"), vec![Key::Backtab]);
    }

    #[test]
    fn delete_pageup_and_pagedown_are_decoded() {
        assert_eq!(keys(b"\x1b[3~"), vec![Key::Delete]);
        assert_eq!(keys(b"\x1b[5~"), vec![Key::PageUp]);
        assert_eq!(keys(b"\x1b[6~"), vec![Key::PageDown]);
    }

    #[test]
    fn a_modified_arrow_is_still_that_arrow() {
        // Ctrl-Right arrives as `ESC [ 1 ; 5 C`.
        assert_eq!(keys(b"\x1b[1;5C"), vec![Key::Right]);
    }

    #[test]
    fn a_split_escape_sequence_is_left_for_the_next_read() {
        let first = decode(b"\x1b[");
        assert!(first.keys.is_empty());
        assert_eq!(first.consumed, 0);

        let second = decode(b"\x1b[A");
        assert_eq!(second.keys, vec![Key::Up]);
        assert_eq!(second.consumed, 3);
    }

    #[test]
    fn a_split_utf8_character_is_left_for_the_next_read() {
        // "你" is three bytes; only two have arrived.
        let partial = &"你".as_bytes()[..2];
        let first = decode(partial);
        assert!(first.keys.is_empty());
        assert_eq!(first.consumed, 0);
    }

    #[test]
    fn a_multibyte_character_is_one_key() {
        let decoded = decode("你".as_bytes());
        assert_eq!(decoded.keys, vec![Key::Char('你')]);
        assert_eq!(decoded.consumed, 3);
    }

    #[test]
    fn a_lone_escape_is_incomplete_not_escape() {
        // A terminal sends ESC alone for the Esc key, but it is indistinguishable
        // from the start of a sequence. Waiting is the safer reading: the caller
        // resolves it on the next read or on a timeout.
        let decoded = decode(b"\x1b");
        assert!(decoded.keys.is_empty());
        assert_eq!(decoded.consumed, 0);
    }

    #[test]
    fn escape_followed_by_a_character_is_escape_then_that_character() {
        // A terminal that sends ESC then a letter means the user pressed Esc and
        // then typed. Both keys are real, so both are reported.
        let decoded = decode(b"\x1bj");
        assert_eq!(decoded.keys, vec![Key::Escape, Key::Char('j')]);
        assert_eq!(decoded.consumed, 2);
    }

    #[test]
    fn an_unknown_csi_sequence_is_skipped_whole() {
        // Focus-in report from a terminal that sends them anyway.
        let decoded = decode(b"\x1b[I");
        assert!(decoded.keys.is_empty());
        assert_eq!(decoded.consumed, 3);
    }

    #[test]
    fn an_unknown_control_byte_does_not_wedge_the_reader() {
        let decoded = decode(&[0x01, b'a']);
        assert_eq!(decoded.keys, vec![Key::Char('a')]);
        assert_eq!(decoded.consumed, 2);
    }

    #[test]
    fn a_malformed_utf8_lead_is_skipped_and_parsing_continues() {
        let decoded = decode(&[0xff, b'o', b'k']);
        assert_eq!(decoded.keys, vec![Key::Char('o'), Key::Char('k')]);
        assert_eq!(decoded.consumed, 3);
    }

    #[test]
    fn several_keys_in_one_read_are_all_reported_in_order() {
        let decoded = decode(b"ab\x1b[A\r");
        assert_eq!(
            decoded.keys,
            vec![Key::Char('a'), Key::Char('b'), Key::Up, Key::Enter]
        );
        assert_eq!(decoded.consumed, 6);
    }

    #[test]
    fn an_incomplete_tail_does_not_discard_earlier_keys() {
        let decoded = decode(b"ab\x1b[");
        assert_eq!(decoded.keys, vec![Key::Char('a'), Key::Char('b')]);
        assert_eq!(decoded.consumed, 2);
    }
}

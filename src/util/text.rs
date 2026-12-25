//! Text: lines as Python splits them, control characters, and Windows-1252.

use std::borrow::Cow;

/// The characters that end a line for Python's `str.splitlines()`.
pub const LINE_BREAKS: &[char] =
    &['\n', '\r', '\u{0b}', '\u{0c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}'];

/// Split text into lines, as Python's `str.splitlines()` does ("\r\n" is one line break).
pub fn split_lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if LINE_BREAKS.contains(&c) {
            lines.push(&text[start..i]);
            let mut end = i + c.len_utf8();
            if c == '\r' && chars.peek().is_some_and(|&(_, next)| next == '\n') {
                chars.next();
                end += 1;
            }
            start = end;
        }
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// The text for a terminal: each control character becomes its escape (`\\u{1b}`), but line feeds and tabs stay. Names
/// from a collection or a plugin can contain control characters, which can change or hide the text on a terminal.
pub fn printable(text: &str) -> Cow<'_, str> {
    // U+202A..U+202E and U+2066..U+2069 change the direction of the text after them
    let unsafe_ = |c: char| {
        (c.is_control() && c != '\n' && c != '\t') || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    if !text.contains(unsafe_) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if unsafe_(c) { out.extend(c.escape_unicode()) } else { out.push(c) }
    }
    Cow::Owned(out)
}

/// Return true for a text that means yes: "true", "yes" or "1" (not case-sensitive, spaces ignored).
pub fn is_yes(text: &str) -> bool {
    matches!(text.trim().to_lowercase().as_str(), "true" | "yes" | "1")
}

/// Decode Windows-1252 text (Morrowind.ini, plugin headers). Undefined bytes become U+FFFD.
pub fn decode_cp1252(bytes: &[u8]) -> String {
    const HIGH: [char; 32] = [
        '€', '\u{fffd}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{fffd}', 'Ž', '\u{fffd}',
        '\u{fffd}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{fffd}', 'ž', 'Ÿ',
    ];
    bytes
        .iter()
        .map(|&b| match b {
            0x80..=0x9f => HIGH[(b - 0x80) as usize],
            _ => b as char,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest::rstest]
    #[case::ascii(b"abc", "abc")]
    #[case::euro(b"\x80", "€")]
    #[case::quotes(b"\x91\x92\x93\x94", "‘’“”")]
    #[case::last_high(b"\x9f", "Ÿ")]
    #[case::undefined(b"\x81\x8d\x8f\x90\x9d", "\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}")]
    #[case::latin1(b"\x7f\xa0\xe9\xff", "\u{7f}\u{a0}éÿ")]
    fn windows_1252(#[case] bytes: &[u8], #[case] expected: &str) {
        assert_eq!(decode_cp1252(bytes), expected);
    }

    #[rstest]
    #[case::normal("Tamriel Data – Ä\n\tx", "Tamriel Data – Ä\n\tx")]
    #[case::clear_line("a\r\x1b[Kb", "a\\u{d}\\u{1b}[Kb")]
    #[case::c1_and_delete("\u{9b}2J\u{7f}", "\\u{9b}2J\\u{7f}")]
    #[case::direction("\u{202e}cba", "\\u{202e}cba")]
    fn control_characters_are_escaped(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(printable(text), expected);
    }

    #[rstest]
    #[case::line_ends("a\r\nb\rc\u{2028}d\n", &["a", "b", "c", "d"])]
    #[case::empty_line("a\n\nb", &["a", "", "b"])]
    fn lines_like_python(#[case] text: &str, #[case] expected: &[&str]) {
        assert_eq!(split_lines(text), expected);
    }
}

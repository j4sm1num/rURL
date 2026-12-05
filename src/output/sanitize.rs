// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! Neutralize terminal control sequences in untrusted text before it is
//! written to a terminal. A server must not be able to move the cursor,
//! rewrite earlier output, set the clipboard (OSC 52), change the window
//! title, or hide text with bidi overrides.
//!
//! Escaped forms are visible and unambiguous: `\x1b`, `\u{9b}`, `\xff`.

use std::fmt::Write as _;

/// Characters that are dangerous or invisible on a terminal.
fn needs_escape(c: char, next: Option<char>) -> bool {
    match c {
        '\n' | '\t' => false,
        // CR is fine as part of CRLF, but a lone CR can overwrite the line.
        '\r' => next != Some('\n'),
        // C0 controls, DEL and C1 controls (U+0080..U+009F, includes CSI U+009B).
        c if c.is_control() => true,
        // Bidirectional overrides/isolates ("Trojan Source").
        '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => true,
        _ => false,
    }
}

fn escape_char(c: char, out: &mut String) {
    let cp = u32::from(c);
    if cp < 0x80 {
        let _ = write!(out, "\\x{cp:02x}");
    } else {
        let _ = write!(out, "\\u{{{cp:x}}}");
    }
}

/// Sanitize a complete string.
pub fn sanitize_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    push_sanitized(s, &mut out);
    out
}

fn push_sanitized(s: &str, out: &mut String) {
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if needs_escape(c, chars.peek().copied()) {
            escape_char(c, out);
        } else {
            out.push(c);
        }
    }
}

/// Render arbitrary bytes for a terminal: valid UTF-8 is sanitized, invalid
/// bytes are shown as `\xNN`.
pub fn sanitize_bytes(bytes: &[u8]) -> String {
    let mut s = StreamSanitizer::default();
    let mut out = s.push(bytes);
    out.push_str(&s.finish());
    out
}

/// Incremental sanitizer for a byte stream; UTF-8 sequences and CRLF pairs
/// split across chunks are handled correctly.
#[derive(Debug, Default)]
pub struct StreamSanitizer {
    carry: Vec<u8>,
}

impl StreamSanitizer {
    pub fn push(&mut self, chunk: &[u8]) -> String {
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(chunk);
        let mut out = String::with_capacity(buf.len());
        let mut rest: &[u8] = &buf;
        loop {
            match std::str::from_utf8(rest) {
                Ok(s) => {
                    // Keep a trailing CR: it may be the first half of CRLF.
                    if let Some(head) = s.strip_suffix('\r') {
                        push_sanitized(head, &mut out);
                        self.carry.push(b'\r');
                    } else {
                        push_sanitized(s, &mut out);
                    }
                    break;
                }
                Err(e) => {
                    let (valid, after) = rest.split_at(e.valid_up_to());
                    // `valid` is UTF-8 by construction.
                    push_sanitized(&String::from_utf8_lossy(valid), &mut out);
                    match e.error_len() {
                        None => {
                            // Truncated sequence at the end: wait for more data.
                            self.carry.extend_from_slice(after);
                            break;
                        }
                        Some(n) => {
                            let (bad, tail) = after.split_at(n.min(after.len()));
                            for b in bad {
                                let _ = write!(out, "\\x{b:02x}");
                            }
                            rest = tail;
                        }
                    }
                }
            }
        }
        out
    }

    pub fn finish(&mut self) -> String {
        let rest = std::mem::take(&mut self.carry);
        let mut out = String::new();
        for b in rest {
            let _ = write!(out, "\\x{b:02x}");
        }
        out
    }
}

/// Heuristic: does this look like binary data rather than text?
/// `text_type` is true when the Content-Type declares text.
pub fn looks_binary(sample: &[u8], text_type: bool) -> bool {
    if sample.contains(&0) {
        return true;
    }
    if text_type {
        return false;
    }
    match std::str::from_utf8(sample) {
        Ok(_) => false,
        // A sequence cut off at the end of the sample is not evidence.
        Err(e) => e.error_len().is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_terminal_sequences() {
        assert_eq!(sanitize_str("ok\x1b[2Jbad"), "ok\\x1b[2Jbad");
        assert_eq!(sanitize_str("\x1b]52;c;ZXZpbA==\x07"), "\\x1b]52;c;ZXZpbA==\\x07");
        assert_eq!(sanitize_str("a\u{9b}31m"), "a\\u{9b}31m");
        assert_eq!(sanitize_str("abc\u{202e}cba"), "abc\\u{202e}cba");
        assert_eq!(sanitize_str("line1\r\nline2\n\tx"), "line1\r\nline2\n\tx");
        assert_eq!(sanitize_str("progress\roverwrite"), "progress\\x0doverwrite");
        assert_eq!(sanitize_str("привет 👋"), "привет 👋");
    }

    #[test]
    fn stream_handles_split_sequences() {
        let text = "héllo\r\nwörld\x1b";
        let bytes = text.as_bytes();
        for split in 0..=bytes.len() {
            let mut s = StreamSanitizer::default();
            let (a, b) = bytes.split_at(split);
            let mut out = s.push(a);
            out.push_str(&s.push(b));
            out.push_str(&s.finish());
            assert_eq!(out, "héllo\r\nwörld\\x1b", "split at {split}");
        }
    }

    #[test]
    fn invalid_utf8_is_escaped() {
        assert_eq!(sanitize_bytes(b"a\xffb"), "a\\xffb");
        assert_eq!(sanitize_bytes(b"a\xe2\x82"), "a\\xe2\\x82");
    }

    #[test]
    fn binary_detection() {
        assert!(looks_binary(b"PK\x03\x04\0\0", false));
        assert!(looks_binary(b"\xff\xd8\xff\xe0", false));
        assert!(!looks_binary("plain текст".as_bytes(), false));
        assert!(!looks_binary(b"latin1 caf\xe9", true));
        // Truncated multi-byte char at the end of the sample.
        assert!(!looks_binary(b"abc\xd0", false));
    }
}

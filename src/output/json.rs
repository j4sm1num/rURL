// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

//! A validating JSON pretty-printer that works on tokens, so the output is
//! byte-for-byte faithful: numbers keep their exact spelling (`1e400`,
//! 30-digit integers), string escapes are preserved, duplicate keys and key
//! order are kept. Invalid JSON yields `None` and is printed as-is.

use std::fmt::Write as _;

use super::sanitize::sanitize_str;
use super::theme::Theme;

const MAX_DEPTH: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Container {
    Object,
    Array,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expect {
    Value,
    /// Right after `{`: a key or `}`.
    KeyOrClose,
    /// After `,` in an object.
    Key,
    Colon,
    /// Right after `[`: a value or `]`.
    ValueOrClose,
    CommaOrClose,
    End,
}

struct Out<'t> {
    buf: String,
    theme: Option<&'t Theme>,
    indent: usize,
    sanitize: bool,
}

impl Out<'_> {
    fn newline(&mut self, depth: usize) {
        self.buf.push('\n');
        for _ in 0..depth.saturating_mul(self.indent) {
            self.buf.push(' ');
        }
    }

    fn styled(&mut self, s: &str, style: Option<anstyle::Style>) {
        // Strings may legally contain C1 controls and bidi overrides.
        let sanitized;
        let s = if self.sanitize {
            sanitized = sanitize_str(s);
            sanitized.as_str()
        } else {
            s
        };
        match style {
            Some(st) => {
                let _ = write!(self.buf, "{st}{s}{st:#}");
            }
            None => self.buf.push_str(s),
        }
    }
}

/// Pretty-print `input` with `indent` spaces, optionally colored; with
/// `sanitize`, terminal-unsafe characters inside strings are escaped.
pub fn format(input: &str, indent: usize, theme: Option<&Theme>, sanitize: bool) -> Option<String> {
    let mut out = Out {
        buf: String::with_capacity(input.len().saturating_add(input.len() / 2)),
        theme,
        indent,
        sanitize,
    };
    let mut stack: Vec<Container> = Vec::new();
    let mut expect = Expect::Value;
    let bytes = input.as_bytes();
    let mut i = 0usize;
    // A UTF-8 BOM is tolerated.
    if input.starts_with('\u{feff}') {
        i = 3;
    }

    loop {
        while let Some(b) = bytes.get(i) {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                i += 1;
            } else {
                break;
            }
        }
        let Some(&b) = bytes.get(i) else {
            break;
        };

        match b {
            b'{' | b'[' => {
                if !matches!(expect, Expect::Value | Expect::ValueOrClose) {
                    return None;
                }
                if expect == Expect::ValueOrClose {
                    out.newline(stack.len());
                }
                if stack.len() >= MAX_DEPTH {
                    return None;
                }
                out.buf.push(char::from(b));
                if b == b'{' {
                    stack.push(Container::Object);
                    expect = Expect::KeyOrClose;
                } else {
                    stack.push(Container::Array);
                    expect = Expect::ValueOrClose;
                }
                i += 1;
            }
            b'}' | b']' => {
                let want = if b == b'}' {
                    Container::Object
                } else {
                    Container::Array
                };
                if stack.last() != Some(&want) {
                    return None;
                }
                let empty = matches!(expect, Expect::KeyOrClose | Expect::ValueOrClose);
                if !empty && expect != Expect::CommaOrClose {
                    return None;
                }
                stack.pop();
                if !empty {
                    out.newline(stack.len());
                }
                out.buf.push(char::from(b));
                expect = after_value(&stack);
                i += 1;
            }
            b',' => {
                if expect != Expect::CommaOrClose {
                    return None;
                }
                out.buf.push(',');
                out.newline(stack.len());
                expect = if stack.last() == Some(&Container::Object) {
                    Expect::Key
                } else {
                    Expect::Value
                };
                i += 1;
            }
            b':' => {
                if expect != Expect::Colon {
                    return None;
                }
                out.buf.push_str(": ");
                expect = Expect::Value;
                i += 1;
            }
            b'"' => {
                let end = scan_string(bytes, i)?;
                let s = input.get(i..end)?;
                match expect {
                    Expect::KeyOrClose | Expect::Key => {
                        if expect == Expect::KeyOrClose {
                            out.newline(stack.len());
                        }
                        let st = out.theme.map(|t| t.json_key);
                        out.styled(s, st);
                        expect = Expect::Colon;
                    }
                    Expect::Value | Expect::ValueOrClose => {
                        if expect == Expect::ValueOrClose {
                            out.newline(stack.len());
                        }
                        let st = out.theme.map(|t| t.json_string);
                        out.styled(s, st);
                        expect = after_value(&stack);
                    }
                    _ => return None,
                }
                i = end;
            }
            _ => {
                if !matches!(expect, Expect::Value | Expect::ValueOrClose) {
                    return None;
                }
                let (end, is_number) = scan_scalar(bytes, i)?;
                let s = input.get(i..end)?;
                if expect == Expect::ValueOrClose {
                    out.newline(stack.len());
                }
                let st = out
                    .theme
                    .map(|t| if is_number { t.json_number } else { t.json_literal });
                out.styled(s, st);
                expect = after_value(&stack);
                i = end;
            }
        }
    }

    (expect == Expect::End && stack.is_empty()).then_some(out.buf)
}

fn after_value(stack: &[Container]) -> Expect {
    if stack.is_empty() {
        Expect::End
    } else {
        Expect::CommaOrClose
    }
}

/// Returns the index just past the closing quote.
fn scan_string(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    loop {
        let b = *bytes.get(i)?;
        match b {
            b'"' => return Some(i + 1),
            b'\\' => {
                let e = *bytes.get(i + 1)?;
                match e {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => i += 2,
                    b'u' => {
                        let hex = bytes.get(i + 2..i + 6)?;
                        if !hex.iter().all(u8::is_ascii_hexdigit) {
                            return None;
                        }
                        i += 6;
                    }
                    _ => return None,
                }
            }
            0x00..=0x1f => return None,
            _ => i += 1,
        }
    }
}

/// Scan `true`/`false`/`null` or a number. Returns (end, `is_number`).
fn scan_scalar(bytes: &[u8], start: usize) -> Option<(usize, bool)> {
    for lit in [&b"true"[..], b"false", b"null"] {
        if bytes.get(start..start + lit.len()) == Some(lit) {
            return Some((start + lit.len(), false));
        }
    }
    let mut i = start;
    let digits = |i: &mut usize| {
        let s = *i;
        while bytes.get(*i).is_some_and(u8::is_ascii_digit) {
            *i += 1;
        }
        *i > s
    };
    if bytes.get(i) == Some(&b'-') {
        i += 1;
    }
    match bytes.get(i) {
        Some(b'0') => i += 1,
        Some(b'1'..=b'9') => {
            digits(&mut i);
        }
        _ => return None,
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        if !digits(&mut i) {
            return None;
        }
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if !digits(&mut i) {
            return None;
        }
    }
    Some((i, true))
}

/// Is this Content-Type JSON (`application/json`, `application/x+json`, ...)?
pub fn is_json_mime(content_type: &str) -> bool {
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    essence == "application/json" || essence == "text/json" || essence.ends_with("+json")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(s: &str) -> Option<String> {
        format(s, 2, None, false)
    }

    #[test]
    fn sanitizes_strings_when_asked() {
        let out = format("[\"a\u{9b}b\"]", 2, None, true).unwrap();
        assert_eq!(out, "[\n  \"a\\u{9b}b\"\n]");
    }

    #[test]
    fn formats_nested() {
        assert_eq!(
            f(r#"{"a":1,"b":[true,null,{}],"c":{"d":"x"},"e":[]}"#).unwrap(),
            "{\n  \"a\": 1,\n  \"b\": [\n    true,\n    null,\n    {}\n  ],\n  \"c\": {\n    \"d\": \"x\"\n  },\n  \"e\": []\n}"
        );
        assert_eq!(f("  42 ").unwrap(), "42");
        assert_eq!(f("\"s\"").unwrap(), "\"s\"");
    }

    #[test]
    fn preserves_exact_values() {
        let input = r#"[1e400,123456789012345678901234567890,-0.0,"é\n",{"k":1,"k":2}]"#;
        let out = f(input).unwrap();
        assert!(out.contains("1e400"));
        assert!(out.contains("123456789012345678901234567890"));
        assert!(out.contains("-0.0"));
        assert!(out.contains(r#""é\n""#));
        assert_eq!(out.matches("\"k\"").count(), 2);
    }

    #[test]
    fn rejects_invalid() {
        for bad in [
            "",
            "{",
            "}",
            "[1,]",
            "{\"a\"}",
            "{\"a\":}",
            "{a:1}",
            "01",
            "1.",
            "1e",
            "tru",
            "[1 2]",
            "\"unterminated",
            "\"bad\\x\"",
            "\"ctrl\u{1}\"",
            "{\"a\":1,}",
            "[] []",
            "-",
            "+1",
            ".5",
        ] {
            assert!(f(bad).is_none(), "accepted {bad:?}");
        }
    }

    #[test]
    fn depth_limit() {
        let deep = "[".repeat(MAX_DEPTH + 1) + &"]".repeat(MAX_DEPTH + 1);
        assert!(f(&deep).is_none());
        let ok = "[".repeat(10) + &"]".repeat(10);
        assert!(f(&ok).is_some());
    }

    #[test]
    fn mime_detection() {
        assert!(is_json_mime("application/json; charset=utf-8"));
        assert!(is_json_mime("application/problem+json"));
        assert!(!is_json_mime("text/html"));
    }
}

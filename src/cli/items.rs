// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! Parser for request items (`Name:Value`, `key=value`, `key:=json`, ...).
//!
//! The parser is a pure function over a string, which makes it easy to test
//! exhaustively and to fuzz.

use std::path::PathBuf;

/// One request item from the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// `Name:Value`
    Header { name: String, value: String },
    /// `Name:` — remove a default header.
    HeaderRemove { name: String },
    /// `Name;` — send the header with an empty value.
    HeaderEmpty { name: String },
    /// `key==value`
    Query { key: String, value: String },
    /// `key=value`
    Data { key: String, value: String },
    /// `key=@file`
    DataFile { key: String, path: PathBuf },
    /// `key:=json`
    Json { key: String, raw: String },
    /// `key:=@file`
    JsonFile { key: String, path: PathBuf },
    /// `field@path[;type=mime]`
    File {
        field: String,
        path: PathBuf,
        mime: Option<String>,
    },
}

impl Item {
    pub fn is_data(&self) -> bool {
        matches!(
            self,
            Item::Data { .. }
                | Item::DataFile { .. }
                | Item::Json { .. }
                | Item::JsonFile { .. }
                | Item::File { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sep {
    JsonFile, // :=@
    DataFile, // =@
    Query,    // ==
    Json,     // :=
    Data,     // =
    File,     // @
    Header,   // :
    Empty,    // ;
}

/// Separators ordered longest first, so that at a given position the most
/// specific separator wins (`:=@` before `:=` before `:`).
const SEPARATORS: &[(&str, Sep)] = &[
    (":=@", Sep::JsonFile),
    ("=@", Sep::DataFile),
    ("==", Sep::Query),
    (":=", Sep::Json),
    ("=", Sep::Data),
    ("@", Sep::File),
    (":", Sep::Header),
    (";", Sep::Empty),
];

/// Parse a single request item. Returns `None` if the string contains no
/// separator (i.e. it is not an item at all).
pub fn parse_item(input: &str) -> Result<Option<Item>, String> {
    let Some((key, sep, value)) = split(input) else {
        return Ok(None);
    };

    let item = match sep {
        Sep::Header => {
            if key.is_empty() {
                return Err(format!("'{input}': header name is empty"));
            }
            if value.is_empty() {
                Item::HeaderRemove { name: key }
            } else {
                Item::Header {
                    name: key,
                    value: value.trim_start().to_owned(),
                }
            }
        }
        Sep::Empty => {
            if key.is_empty() {
                return Err(format!("'{input}': header name is empty"));
            }
            if !value.is_empty() {
                // `a;b` is not a header item: treat it as "not an item" so
                // the caller can report it properly.
                return Ok(None);
            }
            Item::HeaderEmpty { name: key }
        }
        Sep::Query => Item::Query { key, value },
        Sep::Data => Item::Data { key, value },
        Sep::Json => Item::Json { key, raw: value },
        Sep::DataFile => Item::DataFile {
            key,
            path: non_empty_path(input, value)?,
        },
        Sep::JsonFile => Item::JsonFile {
            key,
            path: non_empty_path(input, value)?,
        },
        Sep::File => {
            if key.is_empty() {
                return Err(format!("'{input}': form field name is empty"));
            }
            let (path, mime) = match value.rsplit_once(";type=") {
                Some((p, m)) if !m.is_empty() => (p.to_owned(), Some(m.to_owned())),
                _ => (value, None),
            };
            Item::File {
                field: key,
                path: non_empty_path(input, path)?,
                mime,
            }
        }
    };
    Ok(Some(item))
}

fn non_empty_path(input: &str, p: String) -> Result<PathBuf, String> {
    if p.is_empty() {
        Err(format!("'{input}': file path is empty"))
    } else {
        Ok(PathBuf::from(p))
    }
}

/// Find the first unescaped separator. Backslash escapes the next character
/// in the key part; the value part is taken verbatim.
fn split(input: &str) -> Option<(String, Sep, String)> {
    let mut key = String::new();
    let mut rest = input;
    loop {
        if rest.is_empty() {
            return None;
        }
        if let Some(after) = rest.strip_prefix('\\') {
            let mut chars = after.chars();
            match chars.next() {
                Some(c) => {
                    key.push(c);
                    rest = chars.as_str();
                }
                None => {
                    key.push('\\');
                    rest = "";
                }
            }
            continue;
        }
        for (token, sep) in SEPARATORS {
            if let Some(value) = rest.strip_prefix(token) {
                return Some((key, *sep, value.to_owned()));
            }
        }
        let mut chars = rest.chars();
        if let Some(c) = chars.next() {
            key.push(c);
        }
        rest = chars.as_str();
    }
}

/// Looks like an HTTP method: an all-uppercase token such as `GET` or `PURGE`.
pub fn looks_like_method(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 20
        && s.bytes()
            .all(|b| b.is_ascii_uppercase() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Item {
        parse_item(s).unwrap().unwrap()
    }

    #[test]
    fn headers() {
        assert_eq!(
            p("X-Api-Key: abc"),
            Item::Header {
                name: "X-Api-Key".into(),
                value: "abc".into()
            }
        );
        assert_eq!(
            p("User-Agent:"),
            Item::HeaderRemove {
                name: "User-Agent".into()
            }
        );
        assert_eq!(
            p("X-Empty;"),
            Item::HeaderEmpty {
                name: "X-Empty".into()
            }
        );
        // Value may contain further separators.
        assert_eq!(
            p("Referer:http://a.b/c?x=1"),
            Item::Header {
                name: "Referer".into(),
                value: "http://a.b/c?x=1".into()
            }
        );
    }

    #[test]
    fn data_and_json() {
        assert_eq!(
            p("name=Ann"),
            Item::Data {
                key: "name".into(),
                value: "Ann".into()
            }
        );
        assert_eq!(
            p("email=a@b.c"),
            Item::Data {
                key: "email".into(),
                value: "a@b.c".into()
            }
        );
        assert_eq!(
            p("n:=1"),
            Item::Json {
                key: "n".into(),
                raw: "1".into()
            }
        );
        assert_eq!(
            p("q==rust lang"),
            Item::Query {
                key: "q".into(),
                value: "rust lang".into()
            }
        );
        assert_eq!(
            p("x="),
            Item::Data {
                key: "x".into(),
                value: String::new()
            }
        );
        assert_eq!(
            p("cfg:=@a.json"),
            Item::JsonFile {
                key: "cfg".into(),
                path: "a.json".into()
            }
        );
        assert_eq!(
            p("bio=@bio.txt"),
            Item::DataFile {
                key: "bio".into(),
                path: "bio.txt".into()
            }
        );
    }

    #[test]
    fn files() {
        assert_eq!(
            p("avatar@me.png;type=image/png"),
            Item::File {
                field: "avatar".into(),
                path: "me.png".into(),
                mime: Some("image/png".into())
            }
        );
        assert!(parse_item("@x").is_err());
    }

    #[test]
    fn escaping() {
        assert_eq!(
            p(r"a\:b=c"),
            Item::Data {
                key: "a:b".into(),
                value: "c".into()
            }
        );
        assert_eq!(
            p(r"a\=b==c"),
            Item::Query {
                key: "a=b".into(),
                value: "c".into()
            }
        );
        assert_eq!(parse_item(r"a\=b").unwrap(), None);
    }

    #[test]
    fn non_items() {
        assert_eq!(parse_item("plainword").unwrap(), None);
        assert_eq!(parse_item("").unwrap(), None);
        assert_eq!(parse_item("a;b").unwrap(), None);
        assert!(parse_item(":value").is_err());
    }

    #[test]
    fn method_detection() {
        assert!(looks_like_method("GET"));
        assert!(looks_like_method("M-SEARCH"));
        assert!(!looks_like_method("get"));
        assert!(!looks_like_method("example.com"));
    }

    #[test]
    fn never_panics_on_arbitrary_input() {
        // Cheap deterministic "fuzz": every prefix/suffix of a nasty string.
        let nasty = "\\:=@==:=;\\\u{1F600}a\\\0b:=@=;@\\";
        for i in 0..=nasty.len() {
            for j in i..=nasty.len() {
                if let (true, true) = (nasty.is_char_boundary(i), nasty.is_char_boundary(j)) {
                    let _ = parse_item(&nasty[i..j]);
                }
            }
        }
    }
}

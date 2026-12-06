// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

//! Minimal `.netrc` support with a permission check: the file is ignored
//! (with a warning) unless only its owner can read it.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetrcEntry {
    pub login: String,
    pub password: String,
}

pub fn default_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("NETRC") {
        return Some(PathBuf::from(p));
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let home = PathBuf::from(home);
    let unix = home.join(".netrc");
    if cfg!(windows) && !unix.exists() {
        return Some(home.join("_netrc"));
    }
    Some(unix)
}

/// Look up credentials for `host` in the netrc file at `path`.
/// Returns `Err(warning)` when the file exists but must not be used.
pub fn lookup(path: &Path, host: &str) -> Result<Option<NetrcEntry>, String> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Ok(None);
    };
    check_permissions(path, &meta)?;
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(parse_lookup(&text, host))
}

#[cfg(unix)]
fn check_permissions(path: &Path, meta: &std::fs::Metadata) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let mode = meta.permissions().mode();
    if mode & 0o077 != 0 {
        return Err(format!(
            "ignoring {}: it is accessible by other users (mode {:o}); run: chmod 600 {}",
            path.display(),
            mode & 0o777,
            path.display()
        ));
    }
    // Without libc we cannot call getuid(); the owner of $HOME is a sound proxy.
    if let Some(home) = std::env::var_os("HOME")
        && let Ok(home_meta) = std::fs::metadata(home)
        && home_meta.uid() != meta.uid()
    {
        return Err(format!("ignoring {}: it is not owned by you", path.display()));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_permissions(_path: &Path, _meta: &std::fs::Metadata) -> Result<(), String> {
    Ok(())
}

/// Parse netrc text and return the entry for `host`, or the `default` entry.
pub fn parse_lookup(text: &str, host: &str) -> Option<NetrcEntry> {
    let mut tokens = Tokens::new(text);
    let mut default: Option<NetrcEntry> = None;
    let mut current: Option<(bool, bool, String, String)> = None; // (is_match, is_default, login, password)
    let mut result: Option<NetrcEntry> = None;

    let finish = |cur: &mut Option<(bool, bool, String, String)>,
                  result: &mut Option<NetrcEntry>,
                  default: &mut Option<NetrcEntry>| {
        if let Some((is_match, is_default, login, password)) = cur.take() {
            let entry = NetrcEntry { login, password };
            if is_match && result.is_none() {
                *result = Some(entry);
            } else if is_default && default.is_none() {
                *default = Some(entry);
            }
        }
    };

    while let Some(tok) = tokens.next_token() {
        match tok {
            "machine" => {
                finish(&mut current, &mut result, &mut default);
                let name = tokens.next_token().unwrap_or_default();
                current = Some((
                    name.eq_ignore_ascii_case(host),
                    false,
                    String::new(),
                    String::new(),
                ));
            }
            "default" => {
                finish(&mut current, &mut result, &mut default);
                current = Some((false, true, String::new(), String::new()));
            }
            "login" => {
                let v = tokens.next_token().unwrap_or_default().to_owned();
                if let Some(c) = current.as_mut() {
                    c.2 = v;
                }
            }
            "password" => {
                let v = tokens.next_token().unwrap_or_default().to_owned();
                if let Some(c) = current.as_mut() {
                    c.3 = v;
                }
            }
            "account" => {
                let _ = tokens.next_token();
            }
            "macdef" => {
                finish(&mut current, &mut result, &mut default);
                let _ = tokens.next_token();
                tokens.skip_macro();
            }
            _ => {}
        }
    }
    finish(&mut current, &mut result, &mut default);
    result.or(default)
}

struct Tokens<'a> {
    rest: &'a str,
}

impl<'a> Tokens<'a> {
    fn new(text: &'a str) -> Self {
        Tokens { rest: text }
    }

    fn next_token(&mut self) -> Option<&'a str> {
        loop {
            self.rest = self.rest.trim_start();
            if let Some(comment) = self.rest.strip_prefix('#') {
                self.rest = comment.split_once('\n').map_or("", |(_, r)| r);
                continue;
            }
            break;
        }
        if self.rest.is_empty() {
            return None;
        }
        let end = self.rest.find(char::is_whitespace).unwrap_or(self.rest.len());
        let (tok, rest) = self.rest.split_at(end);
        self.rest = rest;
        Some(tok)
    }

    /// A macro definition runs until an empty line.
    fn skip_macro(&mut self) {
        match self.rest.find("\n\n") {
            Some(pos) => self.rest = self.rest.get(pos..).unwrap_or(""),
            None => self.rest = "",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
# comment
machine api.example.com login alice password s3cret
machine other.org
  login bob
  password hunter2
macdef init
cd /pub
login nope

default login anon password guest
";

    #[test]
    fn finds_entries() {
        assert_eq!(
            parse_lookup(SAMPLE, "api.example.com"),
            Some(NetrcEntry {
                login: "alice".into(),
                password: "s3cret".into()
            })
        );
        assert_eq!(parse_lookup(SAMPLE, "OTHER.org").unwrap().login, "bob");
        assert_eq!(parse_lookup(SAMPLE, "unknown.net").unwrap().login, "anon");
        assert_eq!(parse_lookup("machine a login x", "b"), None);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_world_readable_file() {
        use std::os::unix::fs::PermissionsExt;
        let f = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(f.path(), "machine h login u password p").unwrap();
        std::fs::set_permissions(f.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(lookup(f.path(), "h").is_err());
        std::fs::set_permissions(f.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(lookup(f.path(), "h").unwrap().unwrap().login, "u");
    }
}

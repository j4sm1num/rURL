// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! Optional configuration file with default command-line options.
//!
//! Location: `$RURL_CONFIG`, else `$XDG_CONFIG_HOME/rurl/config.toml`,
//! else `~/.config/rurl/config.toml` (`%APPDATA%\rurl\config.toml` on Windows).
//!
//! ```toml
//! default_options = ["--follow", "--timeout=30s"]
//! ```

use std::ffi::OsString;
use std::path::PathBuf;

use serde::Deserialize;

use crate::error::{Error, Result};

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    #[serde(default)]
    default_options: Vec<String>,
}

fn config_path() -> Option<PathBuf> {
    config_path_from(|name| std::env::var_os(name), cfg!(windows))
}

/// `$RURL_CONFIG`, else `$XDG_CONFIG_HOME/rurl/config.toml`, else
/// `%APPDATA%\rurl\config.toml` on Windows or `~/.config/rurl/config.toml`
/// elsewhere. Empty variables are treated as unset.
fn config_path_from(var: impl Fn(&str) -> Option<OsString>, windows: bool) -> Option<PathBuf> {
    let var = |name: &str| var(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(p) = var("RURL_CONFIG") {
        return Some(p);
    }
    let dir = if let Some(xdg) = var("XDG_CONFIG_HOME") {
        xdg
    } else if windows {
        var("APPDATA")?
    } else {
        var("HOME")?.join(".config")
    };
    Some(dir.join("rurl").join("config.toml"))
}

/// Options that must never be enabled globally from a config file.
fn is_forbidden(opt: &str, next: Option<&str>) -> bool {
    let verify_off = |v: &str| matches!(v.to_ascii_lowercase().as_str(), "no" | "false" | "0" | "off");
    if let Some(v) = opt.strip_prefix("--verify=") {
        return verify_off(v);
    }
    if opt == "--verify" {
        return next.is_some_and(verify_off);
    }
    opt == "--allow-insecure-redirect" || opt == "--show-secrets"
}

/// Insert default options from the config file right after `argv[0]`, so
/// that options given on the command line override them.
pub fn apply(argv: Vec<OsString>) -> Result<Vec<OsString>> {
    if argv.iter().any(|a| a == "--ignore-config") {
        return Ok(argv);
    }
    let Some(path) = config_path() else {
        return Ok(argv);
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(argv),
        Err(e) => {
            return Err(Error::io(
                format!("cannot read config file {}", path.display()),
                e,
            ));
        }
    };
    let cfg: ConfigFile = toml::from_str(&text)
        .map_err(|e| Error::usage(format!("invalid config file {}: {e}", path.display())))?;

    let opts = &cfg.default_options;
    for (i, opt) in opts.iter().enumerate() {
        if !opt.starts_with('-')
            && (i == 0
                || !opts
                    .get(i - 1)
                    .is_some_and(|p| p.starts_with("--") && !p.contains('=')))
        {
            return Err(Error::usage(format!(
                "config file {}: default_options may only contain options, found '{opt}'",
                path.display()
            )));
        }
        if is_forbidden(opt, opts.get(i + 1).map(String::as_str)) {
            return Err(Error::usage(format!(
                "config file {}: '{opt}' weakens security and may only be given on the command line",
                path.display()
            )));
        }
    }

    let mut out = Vec::with_capacity(argv.len() + opts.len());
    let mut it = argv.into_iter();
    if let Some(argv0) = it.next() {
        out.push(argv0);
    }
    out.extend(opts.iter().map(OsString::from));
    out.extend(it);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forbidden_options() {
        assert!(is_forbidden("--verify=no", None));
        assert!(is_forbidden("--verify", Some("no")));
        assert!(!is_forbidden("--verify", Some("/etc/ca.pem")));
        assert!(is_forbidden("--allow-insecure-redirect", None));
        assert!(!is_forbidden("--follow", None));
    }

    #[test]
    fn config_location() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| OsString::from(v))
            }
        };
        let tail = |p: &str| PathBuf::from(p).join("rurl").join("config.toml");

        let all = env(&[
            ("RURL_CONFIG", "/x/c.toml"),
            ("XDG_CONFIG_HOME", "/xdg"),
            ("HOME", "/home/u"),
            ("APPDATA", "/appdata"),
        ]);
        assert_eq!(config_path_from(all, false), Some(PathBuf::from("/x/c.toml")));

        let xdg = env(&[
            ("XDG_CONFIG_HOME", "/xdg"),
            ("HOME", "/home/u"),
            ("APPDATA", "/appdata"),
        ]);
        assert_eq!(config_path_from(xdg, true), Some(tail("/xdg")));

        let plain = env(&[("RURL_CONFIG", ""), ("HOME", "/home/u"), ("APPDATA", "/appdata")]);
        assert_eq!(config_path_from(plain, false), Some(tail("/home/u/.config")));
        assert_eq!(config_path_from(plain, true), Some(tail("/appdata")));

        assert_eq!(config_path_from(env(&[]), false), None);
        assert_eq!(config_path_from(env(&[("HOME", "/home/u")]), true), None);
    }

    #[test]
    fn parses_toml() {
        let cfg: ConfigFile = toml::from_str("default_options = [\"--follow\"]").unwrap();
        assert_eq!(cfg.default_options, vec!["--follow"]);
        assert!(toml::from_str::<ConfigFile>("unknown = 1").is_err());
    }
}

// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

//! URL normalization: default scheme, `:port` shorthand for localhost, and
//! strict rejection of anything that is not a plain http(s) URL.

use url::Url;

use crate::cli::args::Scheme;
use crate::error::{Error, Result};

/// Normalize a user-supplied URL.
///
/// * `:8080/x`  -> `http://localhost:8080/x`
/// * `:/x`      -> `http://localhost/x`
/// * `host/x`   -> `<default scheme>://host/x`
pub fn normalize(input: &str, default_scheme: Scheme) -> Result<Url> {
    let invalid = |reason: &str| Error::InvalidUrl {
        url: input.escape_debug().to_string(),
        reason: reason.to_owned(),
    };

    if input.is_empty() {
        return Err(invalid("empty URL"));
    }
    // WHATWG parsing silently strips tabs/newlines and percent-encodes
    // spaces; we refuse them instead so what is sent is what was typed.
    if input.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid("URL contains whitespace or control characters"));
    }

    let full = if let Some(rest) = input.strip_prefix(':') {
        let rest = rest
            .strip_prefix('/')
            .map_or_else(|| rest.to_owned(), |path| format!("/{path}"));
        // `:8080/x` keeps the port; `:/x` and `:` mean the default port.
        if rest.starts_with('/') || rest.is_empty() {
            format!("http://localhost{rest}")
        } else {
            format!("http://localhost:{rest}")
        }
    } else if has_scheme(input) {
        input.to_owned()
    } else {
        let scheme = match default_scheme {
            Scheme::Http => "http",
            Scheme::Https => "https",
        };
        format!("{scheme}://{input}")
    };

    let url = Url::parse(&full).map_err(|e| invalid(&e.to_string()))?;
    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(invalid(&format!(
                "unsupported scheme '{other}' (only http and https)"
            )));
        }
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(invalid("missing host"));
    }
    Ok(url)
}

fn has_scheme(s: &str) -> bool {
    match s.find("://") {
        Some(pos) => s.get(..pos).is_some_and(|scheme| {
            !scheme.is_empty()
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        }),
        None => false,
    }
}

/// `scheme://host:port` — two URLs with the same origin may share credentials.
pub fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Host and port for connecting (the port is always present for http/https).
pub fn host_port(url: &Url) -> Result<(String, u16)> {
    let host = url
        .host_str()
        .ok_or_else(|| Error::InvalidUrl {
            url: url.to_string(),
            reason: "missing host".into(),
        })?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let port = url.port_or_known_default().ok_or_else(|| Error::InvalidUrl {
        url: url.to_string(),
        reason: "missing port".into(),
    })?;
    Ok((host, port))
}

/// Value for the `Host` header / `:authority`: host plus non-default port.
pub fn authority(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

/// Path and query in origin-form (`/path?query`).
pub fn origin_form(url: &Url) -> String {
    let mut s = url.path().to_owned();
    if let Some(q) = url.query() {
        s.push('?');
        s.push_str(q);
    }
    s
}

/// URL without credentials and fragment, for display and the request line.
pub fn redact(url: &Url) -> String {
    let mut u = url.clone();
    let _ = u.set_username("");
    let _ = u.set_password(None);
    u.set_fragment(None);
    u.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str) -> String {
        normalize(s, Scheme::Https).unwrap().to_string()
    }

    #[test]
    fn shorthands() {
        assert_eq!(n(":8080/api"), "http://localhost:8080/api");
        assert_eq!(n(":/api"), "http://localhost/api");
        assert_eq!(n(":"), "http://localhost/");
        assert_eq!(n("example.com"), "https://example.com/");
        assert_eq!(n("example.com:8443/x?y=1"), "https://example.com:8443/x?y=1");
        assert_eq!(n("http://example.com"), "http://example.com/");
        assert_eq!(
            normalize("example.com", Scheme::Http).unwrap().as_str(),
            "http://example.com/"
        );
    }

    #[test]
    fn rejects_bad_urls() {
        assert!(normalize("ftp://example.com", Scheme::Https).is_err());
        assert!(normalize("file:///etc/passwd", Scheme::Https).is_err());
        assert!(normalize("http://exa mple.com", Scheme::Https).is_err());
        assert!(normalize("http://example.com/\r\nX-Injected: 1", Scheme::Https).is_err());
        assert!(normalize("", Scheme::Https).is_err());
        assert!(normalize("http://", Scheme::Https).is_err());
    }

    #[test]
    fn idna() {
        assert_eq!(n("пример.рф"), "https://xn--e1afmkfd.xn--p1ai/");
    }

    #[test]
    fn origins() {
        let a = Url::parse("https://a.com/x").unwrap();
        assert!(same_origin(&a, &Url::parse("https://a.com:443/y").unwrap()));
        assert!(!same_origin(&a, &Url::parse("http://a.com/x").unwrap()));
        assert!(!same_origin(&a, &Url::parse("https://b.a.com/x").unwrap()));
    }

    #[test]
    fn helpers() {
        let u = Url::parse("https://u:p@[::1]:8443/a/b?c=d#frag").unwrap();
        assert_eq!(host_port(&u).unwrap(), ("::1".to_owned(), 8443));
        assert_eq!(authority(&u), "[::1]:8443");
        assert_eq!(origin_form(&u), "/a/b?c=d");
        assert_eq!(redact(&u), "https://[::1]:8443/a/b?c=d");
    }
}

// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

//! Redirect policy.
//!
//! * only http/https targets;
//! * https -> http downgrades are refused unless explicitly allowed;
//! * 303 (and 301/302 for POST) switch to GET and drop the body;
//! * credentials are never forwarded to a different origin (handled by the
//!   caller with [`strip_sensitive`]).

use http::header::{self, HeaderMap, HeaderValue};
use http::{Method, StatusCode};
use url::Url;

use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hop {
    pub url: Url,
    pub method: Method,
    /// Whether the request body must be sent again.
    pub keep_body: bool,
}

pub fn is_redirect(status: StatusCode) -> bool {
    matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
}

/// Compute the next hop, or `None` if the response is not a followable redirect.
pub fn next_hop(
    status: StatusCode,
    method: &Method,
    current: &Url,
    location: Option<&HeaderValue>,
    allow_insecure: bool,
) -> Result<Option<Hop>> {
    if !is_redirect(status) {
        return Ok(None);
    }
    let Some(location) = location else {
        return Ok(None);
    };
    let raw = String::from_utf8_lossy(location.as_bytes());
    let refuse = |reason: &str| Error::Redirect {
        from: crate::cli::url::redact(current),
        to: raw.escape_debug().to_string(),
        reason: reason.to_owned(),
    };
    let mut url = current
        .join(raw.trim())
        .map_err(|e| refuse(&format!("invalid Location: {e}")))?;
    match url.scheme() {
        "http" | "https" => {}
        other => return Err(refuse(&format!("unsupported scheme '{other}'"))),
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(refuse("Location has no host"));
    }
    if current.scheme() == "https" && url.scheme() == "http" && !allow_insecure {
        return Err(refuse("protocol downgrade from https to http"));
    }
    // A fragment in Location replaces ours; it is never sent anyway.
    url.set_fragment(None);

    let new_method = match status.as_u16() {
        303 if *method != Method::HEAD => Method::GET,
        301 | 302 if *method == Method::POST => Method::GET,
        _ => method.clone(),
    };
    let keep_body = new_method == *method;
    Ok(Some(Hop {
        url,
        method: new_method,
        keep_body,
    }))
}

/// Remove credentials and cookies before talking to another origin.
pub fn strip_sensitive(headers: &mut HeaderMap) {
    headers.remove(header::AUTHORIZATION);
    headers.remove(header::COOKIE);
    headers.remove(header::PROXY_AUTHORIZATION);
}

/// Remove headers that describe a body that is no longer sent.
pub fn strip_body_headers(headers: &mut HeaderMap) {
    headers.remove(header::CONTENT_TYPE);
    headers.remove(header::CONTENT_ENCODING);
    headers.remove(header::CONTENT_LANGUAGE);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::needless_pass_by_value)]
    fn hop(status: u16, method: Method, from: &str, to: &str, allow: bool) -> Result<Option<Hop>> {
        next_hop(
            StatusCode::from_u16(status).unwrap(),
            &method,
            &Url::parse(from).unwrap(),
            Some(&HeaderValue::from_str(to).unwrap()),
            allow,
        )
    }

    #[test]
    fn relative_location() {
        let h = hop(302, Method::GET, "https://a.com/x/y", "../z?q=1", false)
            .unwrap()
            .unwrap();
        assert_eq!(h.url.as_str(), "https://a.com/z?q=1");
        assert_eq!(h.method, Method::GET);
    }

    #[test]
    fn method_rewrites() {
        let h = hop(303, Method::PUT, "https://a.com/", "/b", false)
            .unwrap()
            .unwrap();
        assert_eq!(h.method, Method::GET);
        assert!(!h.keep_body);
        let h = hop(302, Method::POST, "https://a.com/", "/b", false)
            .unwrap()
            .unwrap();
        assert_eq!(h.method, Method::GET);
        let h = hop(307, Method::POST, "https://a.com/", "/b", false)
            .unwrap()
            .unwrap();
        assert_eq!(h.method, Method::POST);
        assert!(h.keep_body);
        let h = hop(303, Method::HEAD, "https://a.com/", "/b", false)
            .unwrap()
            .unwrap();
        assert_eq!(h.method, Method::HEAD);
    }

    #[test]
    fn refuses_downgrade_and_odd_schemes() {
        assert!(hop(301, Method::GET, "https://a.com/", "http://a.com/", false).is_err());
        assert!(
            hop(301, Method::GET, "https://a.com/", "http://a.com/", true)
                .unwrap()
                .is_some()
        );
        assert!(hop(301, Method::GET, "http://a.com/", "file:///etc/passwd", true).is_err());
        assert!(hop(301, Method::GET, "http://a.com/", "javascript:alert(1)", true).is_err());
    }

    #[test]
    fn not_a_redirect() {
        assert!(
            hop(200, Method::GET, "https://a.com/", "/b", false)
                .unwrap()
                .is_none()
        );
        assert!(
            next_hop(
                StatusCode::FOUND,
                &Method::GET,
                &Url::parse("https://a.com").unwrap(),
                None,
                false
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn strips_credentials() {
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic x"));
        h.insert(header::COOKIE, HeaderValue::from_static("a=b"));
        h.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
        strip_sensitive(&mut h);
        assert_eq!(h.len(), 1);
    }
}

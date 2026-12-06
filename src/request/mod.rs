// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

//! Turning command-line arguments into a validated [`RequestSpec`].

pub mod auth;
pub mod body;
pub mod netrc;

use std::collections::HashSet;
use std::path::Path;

use bytes::Bytes;
use http::Method;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use url::Url;

use crate::cli::Args;
use crate::cli::items::{self, Item};
use crate::cli::url as urlx;
use crate::error::{Error, Result};
use auth::Credentials;
use body::{BodySource, Multipart};

pub const USER_AGENT: &str = concat!("rurl/", env!("CARGO_PKG_VERSION"));
pub const ACCEPT_ENCODING: &str = "gzip, deflate, br, zstd";

/// Limit for values read with `key=@file` / `key:=@file` (they are held in memory).
const MAX_INLINE_FILE: u64 = 64 * 1024 * 1024;

/// A fully validated request, independent of any connection.
#[derive(Debug)]
pub struct RequestSpec {
    pub method: Method,
    pub url: Url,
    /// Headers as the user will see them, except `Host` and credentials,
    /// which are added per attempt (they depend on the redirect target).
    pub headers: HeaderMap,
    pub body: BodySource,
    /// Credentials bound to the origin of the original URL.
    pub credentials: Option<Credentials>,
    /// Whether `Accept-Encoding` was sent by us and the body must be decoded.
    pub decompress: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyMode {
    Json,
    Form,
    Multipart,
}

/// Split positional arguments into `(method, url, items)`.
pub fn split_positionals(args: &[String]) -> Result<(Option<String>, String, Vec<Item>)> {
    let (method, url, rest) = match args {
        [first, second, rest @ ..] if items::looks_like_method(first) => {
            (Some(first.clone()), second.clone(), rest)
        }
        [url, rest @ ..] => (None, url.clone(), rest),
        [] => return Err(Error::usage("missing URL")),
    };
    let mut parsed = Vec::with_capacity(rest.len());
    for raw in rest {
        match items::parse_item(raw).map_err(Error::Usage)? {
            Some(item) => parsed.push(item),
            None => {
                return Err(Error::usage(format!(
                    "'{raw}' is not a valid request item (expected Name:Value, key=value, key:=json, key==value or field@file)"
                )));
            }
        }
    }
    Ok((method, url, parsed))
}

pub fn build(args: &Args) -> Result<RequestSpec> {
    let (method, raw_url, items) = split_positionals(&args.args)?;
    let mut url = urlx::normalize(&raw_url, args.default_scheme)?;

    // Query items.
    let queries: Vec<(&str, &str)> = items
        .iter()
        .filter_map(|i| match i {
            Item::Query { key, value } => Some((key.as_str(), value.as_str())),
            _ => None,
        })
        .collect();
    if !queries.is_empty() {
        url.query_pairs_mut().extend_pairs(queries);
    }

    // Credentials embedded in the URL are moved out of it, so they are never
    // printed or sent in a request line.
    let mut url_credentials = None;
    if !url.username().is_empty() {
        let user = percent_encoding::percent_decode_str(url.username())
            .decode_utf8_lossy()
            .into_owned();
        let pass = url
            .password()
            .map(|p| {
                percent_encoding::percent_decode_str(p)
                    .decode_utf8_lossy()
                    .into_owned()
            })
            .unwrap_or_default();
        url_credentials = Some(Credentials::basic(&user, &pass));
        let _ = url.set_username("");
        let _ = url.set_password(None);
    }
    url.set_fragment(None);

    // Body.
    let has_files = items.iter().any(|i| matches!(i, Item::File { .. }));
    let has_data = items.iter().any(Item::is_data);
    if args.raw.is_some() && has_data {
        return Err(Error::usage("--raw cannot be combined with data items"));
    }
    if has_files && args.json {
        return Err(Error::usage("file uploads (field@path) cannot be sent as --json"));
    }
    let mode = if args.multipart || has_files {
        BodyMode::Multipart
    } else if args.form {
        BodyMode::Form
    } else {
        BodyMode::Json
    };

    let (body, content_type) = if let Some(raw) = &args.raw {
        let body = match raw.strip_prefix('@') {
            Some("-") => BodySource::stdin(),
            Some(path) => BodySource::file(Path::new(path))?,
            None => BodySource::Bytes(Bytes::from(raw.clone())),
        };
        (body, None)
    } else if has_data || args.multipart {
        build_body(mode, &items)?
    } else {
        (BodySource::Empty, None)
    };

    let method = match method {
        Some(m) => {
            Method::from_bytes(m.as_bytes()).map_err(|_| Error::usage(format!("invalid method '{m}'")))?
        }
        None if !body.is_empty() => Method::POST,
        None => Method::GET,
    };

    // Default headers.
    let downloading = args.download || args.output.is_some();
    let decompress = !args.no_decompress && !downloading;
    let mut headers = HeaderMap::new();
    headers.insert(header::USER_AGENT, HeaderValue::from_static(USER_AGENT));
    let accept = if mode == BodyMode::Json && has_data {
        "application/json, */*;q=0.5"
    } else {
        "*/*"
    };
    headers.insert(header::ACCEPT, HeaderValue::from_static(accept));
    if decompress {
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(ACCEPT_ENCODING));
    }
    if let Some(ct) = content_type {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_str(&ct).map_err(|_| Error::usage("invalid content type"))?,
        );
    }

    // User headers override defaults; repeated user headers are all sent.
    let mut user_set: HashSet<HeaderName> = HashSet::new();
    for item in &items {
        match item {
            Item::Header { name, value } => {
                let name = header_name(name)?;
                let value = HeaderValue::from_str(value).map_err(|_| {
                    Error::usage(format!(
                        "invalid value for header '{name}': control characters are not allowed"
                    ))
                })?;
                if user_set.insert(name.clone()) {
                    headers.insert(name, value);
                } else {
                    headers.append(name, value);
                }
            }
            Item::HeaderRemove { name } => {
                let name = header_name(name)?;
                headers.remove(&name);
                user_set.insert(name);
            }
            Item::HeaderEmpty { name } => {
                let name = header_name(name)?;
                headers.insert(name.clone(), HeaderValue::from_static(""));
                user_set.insert(name);
            }
            _ => {}
        }
    }

    // Credentials: --auth > URL userinfo > netrc. An explicit Authorization
    // header is respected as-is.
    let explicit_auth = headers.contains_key(header::AUTHORIZATION);
    let mut credentials = match &args.auth {
        Some(raw) => Some(Credentials::from_arg(raw, args.auth_type)?),
        None => url_credentials,
    };
    if credentials.is_none() && args.netrc && !explicit_auth {
        credentials = netrc_credentials(&url);
    }
    if explicit_auth && credentials.is_some() {
        return Err(Error::usage(
            "both an Authorization header and --auth/URL credentials were given; use one",
        ));
    }

    Ok(RequestSpec {
        method,
        url,
        headers,
        body,
        credentials,
        decompress,
    })
}

fn header_name(name: &str) -> Result<HeaderName> {
    let hn = HeaderName::from_bytes(name.as_bytes())
        .map_err(|_| Error::usage(format!("invalid header name '{}'", name.escape_debug())))?;
    if hn == header::CONTENT_LENGTH || hn == header::TRANSFER_ENCODING || hn == header::CONNECTION {
        return Err(Error::usage(format!(
            "header '{hn}' is managed by rurl and cannot be set manually"
        )));
    }
    Ok(hn)
}

fn netrc_credentials(url: &Url) -> Option<Credentials> {
    let path = netrc::default_path()?;
    let host = url.host_str()?;
    match netrc::lookup(&path, host) {
        Ok(Some(entry)) => Some(Credentials::basic(&entry.login, &entry.password)),
        Ok(None) => None,
        Err(warning) => {
            crate::output::warn(&warning);
            None
        }
    }
}

fn read_inline_file(path: &Path) -> Result<String> {
    let meta =
        std::fs::metadata(path).map_err(|e| Error::io(format!("cannot read '{}'", path.display()), e))?;
    if meta.len() > MAX_INLINE_FILE {
        return Err(Error::usage(format!(
            "'{}' is too large to embed in a field ({} bytes); use --raw @file to stream it",
            path.display(),
            meta.len()
        )));
    }
    std::fs::read_to_string(path)
        .map_err(|e| Error::io(format!("cannot read '{}' as UTF-8 text", path.display()), e))
}

fn parse_json(source: &str, text: &str) -> Result<serde_json::Value> {
    serde_json::from_str(text).map_err(|e| Error::usage(format!("{source}: invalid JSON: {e}")))
}

fn build_body(mode: BodyMode, items: &[Item]) -> Result<(BodySource, Option<String>)> {
    match mode {
        BodyMode::Json => {
            let mut map = serde_json::Map::new();
            for item in items {
                let (key, value) = match item {
                    Item::Data { key, value } => (key, serde_json::Value::String(value.clone())),
                    Item::DataFile { key, path } => (key, serde_json::Value::String(read_inline_file(path)?)),
                    Item::Json { key, raw } => (key, parse_json(&format!("'{key}:={raw}'"), raw)?),
                    Item::JsonFile { key, path } => (
                        key,
                        parse_json(&path.display().to_string(), &read_inline_file(path)?)?,
                    ),
                    _ => continue,
                };
                map.insert(key.clone(), value);
            }
            let bytes = serde_json::to_vec(&serde_json::Value::Object(map))
                .map_err(|e| Error::usage(format!("cannot serialize JSON body: {e}")))?;
            Ok((
                BodySource::Bytes(Bytes::from(bytes)),
                Some("application/json".into()),
            ))
        }
        BodyMode::Form => {
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            for item in items {
                match item {
                    Item::Data { key, value } => {
                        ser.append_pair(key, value);
                    }
                    Item::DataFile { key, path } => {
                        ser.append_pair(key, &read_inline_file(path)?);
                    }
                    Item::Json { .. } | Item::JsonFile { .. } => {
                        return Err(Error::usage("raw JSON fields (:=) are not supported with --form"));
                    }
                    _ => {}
                }
            }
            Ok((
                BodySource::Bytes(Bytes::from(ser.finish())),
                Some("application/x-www-form-urlencoded".into()),
            ))
        }
        BodyMode::Multipart => {
            let mut m = Multipart::new()?;
            for item in items {
                match item {
                    Item::Data { key, value } => m.add_text(key, value),
                    Item::DataFile { key, path } => m.add_text(key, &read_inline_file(path)?),
                    Item::File { field, path, mime } => m.add_file(field, path, mime.as_deref())?,
                    Item::Json { .. } | Item::JsonFile { .. } => {
                        return Err(Error::usage(
                            "raw JSON fields (:=) are not supported with --multipart",
                        ));
                    }
                    _ => {}
                }
            }
            let ct = m.content_type();
            Ok((BodySource::Multipart(m.finish()), Some(ct)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn spec(argv: &[&str]) -> Result<RequestSpec> {
        let mut full = vec!["rurl", "--ignore-config"];
        full.extend_from_slice(argv);
        build(&Args::try_parse_from(full).unwrap())
    }

    #[test]
    fn get_by_default() {
        let s = spec(&["example.com", "q==1", "X-A:b"]).unwrap();
        assert_eq!(s.method, Method::GET);
        assert_eq!(s.url.as_str(), "https://example.com/?q=1");
        assert_eq!(s.headers["x-a"], "b");
        assert!(s.body.is_empty());
        assert!(s.decompress);
    }

    #[test]
    fn json_body_implies_post() {
        let s = spec(&[
            "example.com",
            "name=Ann",
            "age:=31",
            "big:=123456789012345678901234567890",
        ])
        .unwrap();
        assert_eq!(s.method, Method::POST);
        assert_eq!(s.headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(
            s.body.preview().unwrap(),
            br#"{"name":"Ann","age":31,"big":123456789012345678901234567890}"#
        );
    }

    #[test]
    fn form_body() {
        let s = spec(&["-f", "PUT", "example.com", "a=1 2", "b=&"]).unwrap();
        assert_eq!(s.method, Method::PUT);
        assert_eq!(s.body.preview().unwrap(), b"a=1+2&b=%26");
        assert!(spec(&["-f", "example.com", "n:=1"]).is_err());
    }

    #[test]
    fn header_overrides() {
        let s = spec(&["example.com", "User-Agent:", "Accept:text/html", "X-E;"]).unwrap();
        assert!(!s.headers.contains_key(header::USER_AGENT));
        assert_eq!(s.headers[header::ACCEPT], "text/html");
        assert_eq!(s.headers["x-e"], "");
        assert!(spec(&["example.com", "Content-Length:5"]).is_err());
    }

    #[test]
    fn url_credentials_are_extracted() {
        let s = spec(&["https://u:p%40ss@example.com/x"]).unwrap();
        assert_eq!(s.url.as_str(), "https://example.com/x");
        assert!(matches!(s.credentials, Some(Credentials::Basic { ref user, .. }) if user == "u"));
    }

    #[test]
    fn invalid_items() {
        assert!(spec(&["example.com", "notanitem"]).is_err());
        assert!(spec(&["example.com", "n:=not json"]).is_err());
        assert!(spec(&["--raw", "x", "example.com", "a=b"]).is_err());
    }

    #[test]
    fn downloads_disable_compression() {
        let s = spec(&["-d", "example.com/file"]).unwrap();
        assert!(!s.decompress);
        assert!(!s.headers.contains_key(header::ACCEPT_ENCODING));
    }
}

// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! Printing of request/response heads and of the response body to stdout.

use std::fmt::Write as _;
use std::io::{self, BufWriter, IsTerminal, Stdout, Write};

use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, StatusCode, Version};

use super::json;
use super::sanitize::{self, StreamSanitizer};
use super::theme::Theme;
use crate::cli::Args;
use crate::cli::args::Pretty;
use crate::error::{Error, Result};
use crate::request::body::BodySource;

/// Responses larger than this are not buffered for JSON formatting.
const MAX_FORMAT_BUFFER: usize = 16 * 1024 * 1024;
const STDOUT_BUFFER: usize = 64 * 1024;

/// Which parts of the exchange to print.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PrintSet {
    pub req_head: bool,
    pub req_body: bool,
    pub resp_head: bool,
    pub resp_body: bool,
}

impl PrintSet {
    pub fn from_args(args: &Args, stdout_tty: bool) -> Result<Self> {
        if args.quiet {
            return Ok(PrintSet::default());
        }
        if let Some(spec) = &args.print {
            let mut set = PrintSet::default();
            for c in spec.chars() {
                match c {
                    'H' => set.req_head = true,
                    'B' => set.req_body = true,
                    'h' => set.resp_head = true,
                    'b' => set.resp_body = true,
                    _ => {
                        return Err(Error::usage(format!(
                            "invalid --print character '{c}' (use H, B, h, b)"
                        )));
                    }
                }
            }
            return Ok(set);
        }
        if args.verbose {
            return Ok(PrintSet {
                req_head: true,
                req_body: true,
                resp_head: true,
                resp_body: true,
            });
        }
        if args.offline {
            return Ok(PrintSet {
                req_head: true,
                req_body: true,
                ..PrintSet::default()
            });
        }
        if args.headers {
            return Ok(PrintSet {
                resp_head: true,
                ..PrintSet::default()
            });
        }
        if args.body {
            return Ok(PrintSet {
                resp_body: true,
                ..PrintSet::default()
            });
        }
        // Like httpie: headers + body on a terminal, only the body in a pipe.
        Ok(PrintSet {
            resp_head: stdout_tty,
            resp_body: true,
            ..PrintSet::default()
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct OutputStyle {
    pub colors: bool,
    pub format: bool,
    /// Destination is a terminal: untrusted text is sanitized.
    pub tty: bool,
}

impl OutputStyle {
    pub fn new(pretty: Option<Pretty>, tty: bool) -> Self {
        match pretty {
            // An explicit --pretty is obeyed even in a pipe.
            Some(p) => OutputStyle {
                colors: matches!(p, Pretty::All | Pretty::Colors),
                format: matches!(p, Pretty::All | Pretty::Format),
                tty,
            },
            None => OutputStyle {
                colors: super::colors_allowed(tty),
                format: tty,
                tty,
            },
        }
    }
}

#[derive(Debug)]
pub struct Printer {
    pub set: PrintSet,
    stdout_style: OutputStyle,
    stderr_style: OutputStyle,
    show_secrets: bool,
    theme: Theme,
    out: BufWriter<Stdout>,
    /// Something was already printed to stdout (separates sections).
    wrote: bool,
}

/// Where a header block goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dest {
    Stdout,
    Stderr,
}

fn io_err(e: io::Error) -> Error {
    Error::io("cannot write output", e)
}

impl Printer {
    pub fn new(set: PrintSet, pretty: Option<Pretty>, show_secrets: bool) -> Self {
        let stdout_tty = io::stdout().is_terminal();
        let stderr_tty = io::stderr().is_terminal();
        Printer {
            set,
            stdout_style: OutputStyle::new(pretty, stdout_tty),
            stderr_style: OutputStyle::new(pretty, stderr_tty),
            show_secrets,
            theme: Theme::default(),
            out: BufWriter::with_capacity(STDOUT_BUFFER, io::stdout()),
            wrote: false,
        }
    }

    pub fn stdout_is_tty(&self) -> bool {
        self.stdout_style.tty
    }

    fn style(&self, dest: Dest) -> OutputStyle {
        match dest {
            Dest::Stdout => self.stdout_style,
            Dest::Stderr => self.stderr_style,
        }
    }

    fn emit(&mut self, dest: Dest, text: &str) -> Result<()> {
        match dest {
            Dest::Stdout => {
                self.out.write_all(text.as_bytes()).map_err(io_err)?;
                self.out.flush().map_err(io_err)?;
                self.wrote = true;
            }
            Dest::Stderr => {
                self.out.flush().map_err(io_err)?;
                let mut e = io::stderr().lock();
                let _ = e.write_all(text.as_bytes());
                let _ = e.flush();
            }
        }
        Ok(())
    }

    fn paint(&self, dest: Dest, s: &str, style: anstyle::Style) -> String {
        if self.style(dest).colors {
            format!("{style}{s}{style:#}")
        } else {
            s.to_owned()
        }
    }

    fn headers_block(&self, dest: Dest, headers: &HeaderMap, out: &mut String) {
        for (name, value) in headers {
            let shown = display_value(name, value, self.show_secrets);
            let name = self.paint(dest, &title_case(name.as_str()), self.theme.header_name);
            let _ = writeln!(out, "{name}: {shown}");
        }
    }

    fn separator(&mut self, dest: Dest) -> Result<()> {
        if dest == Dest::Stdout && self.wrote {
            self.emit(dest, "\n")?;
        }
        Ok(())
    }

    pub fn request_head(&mut self, parts: &http::request::Parts) -> Result<()> {
        if !self.set.req_head {
            return Ok(());
        }
        let dest = Dest::Stdout;
        let target = parts
            .uri
            .path_and_query()
            .map_or_else(|| "/".to_owned(), |pq| pq.as_str().to_owned());
        let mut s = String::new();
        let _ = writeln!(
            s,
            "{} {} {}",
            self.paint(dest, parts.method.as_str(), self.theme.method),
            self.paint(dest, &sanitize::sanitize_str(&target), self.theme.url),
            self.paint(dest, version_str(parts.version), self.theme.version)
        );
        if parts.version == Version::HTTP_2
            && let Some(auth) = parts.uri.authority()
        {
            let name = self.paint(dest, ":authority", self.theme.header_name);
            let _ = writeln!(s, "{name}: {auth}");
        }
        self.headers_block(dest, &parts.headers, &mut s);
        self.separator(dest)?;
        self.emit(dest, &s)
    }

    pub fn request_body(&mut self, body: &BodySource, headers: &HeaderMap) -> Result<()> {
        if !self.set.req_body || body.is_empty() {
            return Ok(());
        }
        let style = self.stdout_style;
        let text = match body.preview() {
            Some(bytes) => {
                let is_json = headers
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(json::is_json_mime);
                render_text(bytes, is_json, style, &self.theme).unwrap_or_else(|| binary_notice(style))
            }
            None => format!("+-- {} --+\n", body.describe()),
        };
        self.emit(Dest::Stdout, "\n")?;
        self.emit(Dest::Stdout, &text)
    }

    pub fn response_head(
        &mut self,
        dest: Dest,
        status: StatusCode,
        version: Version,
        headers: &HeaderMap,
    ) -> Result<()> {
        if !self.set.resp_head {
            return Ok(());
        }
        let status_style = match status.as_u16() {
            200..=299 => self.theme.status_ok,
            300..=399 => self.theme.status_redirect,
            _ => self.theme.status_error,
        };
        let reason = status.canonical_reason().unwrap_or("");
        let mut s = String::new();
        let _ = writeln!(
            s,
            "{} {}",
            self.paint(dest, version_str(version), self.theme.version),
            self.paint(
                dest,
                format!("{} {reason}", status.as_u16()).trim_end(),
                status_style
            )
        );
        self.headers_block(dest, headers, &mut s);
        self.separator(dest)?;
        self.emit(dest, &s)
    }

    /// A sink that prints the response body to stdout.
    pub fn body_sink(&mut self, content_type: Option<&str>) -> BodySink<'_> {
        let style = self.stdout_style;
        let is_json = content_type.is_some_and(json::is_json_mime);
        let text_type = content_type.is_some_and(is_text_mime) || is_json;
        let mode = if style.format && is_json {
            Mode::Buffer(Vec::new())
        } else if style.tty {
            Mode::Text { checked: false }
        } else {
            Mode::Raw
        };
        let leading_newline = self.set.resp_head || (self.wrote && self.set.req_head);
        self.wrote = true;
        BodySink {
            out: &mut self.out,
            style,
            theme: self.theme,
            mode,
            text_type,
            sanitizer: StreamSanitizer::default(),
            leading_newline,
            started: false,
            ends_with_newline: true,
        }
    }

    pub fn flush(&mut self) -> Result<()> {
        self.out.flush().map_err(io_err)
    }
}

/// A header value as printed: secrets are masked unless `show_secrets`, and
/// everything is made safe for a terminal.
fn display_value(name: &HeaderName, value: &HeaderValue, show_secrets: bool) -> String {
    let v = String::from_utf8_lossy(value.as_bytes());
    if show_secrets {
        // Header values may contain obs-text bytes; render them safely.
        return sanitize::sanitize_bytes(value.as_bytes());
    }
    if *name == header::SET_COOKIE {
        // Keep the cookie name and its attributes (Path, Expires, ...); hide the value.
        let (pair, attrs) = v
            .split_once(';')
            .map_or((v.as_ref(), None), |(p, a)| (p, Some(a)));
        let mut shown = match pair.split_once('=') {
            Some((cookie, _)) if !cookie.trim().is_empty() => format!("{}=****", cookie.trim()),
            _ => "****".to_owned(),
        };
        if let Some(attrs) = attrs {
            shown.push(';');
            shown.push_str(attrs);
        }
        return sanitize::sanitize_str(&shown);
    }
    if *name == header::COOKIE {
        return "****".to_owned();
    }
    if value.is_sensitive() || *name == header::AUTHORIZATION || *name == header::PROXY_AUTHORIZATION {
        // Keep the scheme ("Basic", "Bearer") visible; hide the credential.
        return match v.split_once(' ') {
            Some((scheme, _)) => format!("{} ****", sanitize::sanitize_str(scheme)),
            None => "****".to_owned(),
        };
    }
    sanitize::sanitize_bytes(value.as_bytes())
}

fn binary_notice(style: OutputStyle) -> String {
    let _ = style;
    "+-- binary data not shown; use --output FILE to save it --+\n".to_owned()
}

fn is_text_mime(ct: &str) -> bool {
    let essence = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    essence.starts_with("text/")
        || essence.ends_with("+xml")
        || matches!(
            essence.as_str(),
            "application/xml"
                | "application/javascript"
                | "application/x-www-form-urlencoded"
                | "application/x-ndjson"
        )
}

/// Render an in-memory body for display. `None` means "binary, not shown".
fn render_text(bytes: &[u8], is_json: bool, style: OutputStyle, theme: &Theme) -> Option<String> {
    if style.tty && sanitize::looks_binary(bytes.get(..8192).unwrap_or(bytes), is_json) {
        return None;
    }
    let formatted = if style.format && is_json {
        std::str::from_utf8(bytes)
            .ok()
            .and_then(|s| json::format(s, 4, style.colors.then_some(theme), style.tty))
    } else {
        None
    };
    let mut text = formatted.unwrap_or_else(|| {
        if style.tty {
            sanitize::sanitize_bytes(bytes)
        } else {
            String::from_utf8_lossy(bytes).into_owned()
        }
    });
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Some(text)
}

fn version_str(v: Version) -> &'static str {
    match v {
        Version::HTTP_09 => "HTTP/0.9",
        Version::HTTP_10 => "HTTP/1.0",
        Version::HTTP_2 => "HTTP/2",
        Version::HTTP_3 => "HTTP/3",
        _ => "HTTP/1.1",
    }
}

/// `content-type` -> `Content-Type` for display (HTTP/2 names are lowercase).
fn title_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut upper = true;
    for c in name.chars() {
        if upper {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        upper = c == '-';
    }
    out
}

/// Whether the body sink wants more data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Continue,
    Stop,
}

#[derive(Debug)]
enum Mode {
    Raw,
    Text { checked: bool },
    Buffer(Vec<u8>),
}

#[derive(Debug)]
pub struct BodySink<'a> {
    out: &'a mut BufWriter<Stdout>,
    style: OutputStyle,
    theme: Theme,
    mode: Mode,
    text_type: bool,
    sanitizer: StreamSanitizer,
    leading_newline: bool,
    started: bool,
    ends_with_newline: bool,
}

impl BodySink<'_> {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        if !self.started {
            self.started = true;
            if self.leading_newline {
                self.out.write_all(b"\n").map_err(io_err)?;
            }
        }
        self.out.write_all(bytes).map_err(io_err)?;
        self.ends_with_newline = bytes.last() == Some(&b'\n');
        Ok(())
    }

    pub fn write_chunk(&mut self, chunk: &[u8]) -> Result<Flow> {
        let flow = match &mut self.mode {
            Mode::Raw => {
                self.write(chunk)?;
                Flow::Continue
            }
            Mode::Text { checked } => {
                if !*checked {
                    *checked = true;
                    if sanitize::looks_binary(chunk.get(..8192).unwrap_or(chunk), self.text_type) {
                        let notice = binary_notice(self.style);
                        self.write(notice.as_bytes())?;
                        self.out.flush().map_err(io_err)?;
                        return Ok(Flow::Stop);
                    }
                }
                let text = self.sanitizer.push(chunk);
                self.write(text.as_bytes())?;
                Flow::Continue
            }
            Mode::Buffer(buf) => {
                if buf.len().saturating_add(chunk.len()) > MAX_FORMAT_BUFFER {
                    // Too large to format: fall back to streaming.
                    let pending = std::mem::take(buf);
                    self.mode = if self.style.tty {
                        Mode::Text { checked: false }
                    } else {
                        Mode::Raw
                    };
                    if self.write_chunk(&pending)? == Flow::Stop {
                        return Ok(Flow::Stop);
                    }
                    return self.write_chunk(chunk);
                }
                buf.extend_from_slice(chunk);
                return Ok(Flow::Continue);
            }
        };
        self.out.flush().map_err(io_err)?;
        Ok(flow)
    }

    pub fn finish(mut self) -> Result<()> {
        match std::mem::replace(&mut self.mode, Mode::Raw) {
            Mode::Buffer(buf) => match render_text(&buf, true, self.style, &self.theme) {
                Some(text) => self.write(text.as_bytes())?,
                None => {
                    let notice = binary_notice(self.style);
                    self.write(notice.as_bytes())?;
                }
            },
            Mode::Text { .. } => {
                let rest = self.sanitizer.finish();
                self.write(rest.as_bytes())?;
                if self.started && !self.ends_with_newline {
                    self.out.write_all(b"\n").map_err(io_err)?;
                }
            }
            Mode::Raw => {}
        }
        self.out.flush().map_err(io_err)
    }
}

/// Print a request that is not going to be sent (`--offline`).
pub fn offline_head(method: &Method, url: &url::Url, headers: &HeaderMap) -> Result<http::request::Parts> {
    let target = crate::cli::url::origin_form(url);
    let mut headers = headers.clone();
    if !headers.contains_key(header::HOST) {
        let host = HeaderValue::from_str(&crate::cli::url::authority(url))
            .map_err(|_| Error::usage("invalid host"))?;
        headers.insert(header::HOST, host);
    }
    let mut req = http::Request::builder()
        .method(method.clone())
        .uri(target)
        .version(Version::HTTP_11)
        .body(())
        .map_err(|e| Error::usage(format!("cannot build request: {e}")))?;
    *req.headers_mut() = headers;
    Ok(req.into_parts().0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_cases_header_names() {
        assert_eq!(title_case("content-type"), "Content-Type");
        assert_eq!(title_case("x-request-id"), "X-Request-Id");
    }

    #[test]
    fn renders_json_without_colors() {
        let style = OutputStyle {
            colors: false,
            format: true,
            tty: true,
        };
        let out = render_text(br#"{"a":"\u001b[2J","b":"x"}"#, true, style, &Theme::default()).unwrap();
        assert_eq!(out, "{\n    \"a\": \"\\u001b[2J\",\n    \"b\": \"x\"\n}\n");
    }

    #[test]
    fn sanitizes_raw_text_on_tty() {
        let style = OutputStyle {
            colors: false,
            format: false,
            tty: true,
        };
        let out = render_text(b"hi\x1b]0;pwned\x07", false, style, &Theme::default()).unwrap();
        assert_eq!(out, "hi\\x1b]0;pwned\\x07\n");
        assert!(render_text(b"\0\x01binary", false, style, &Theme::default()).is_none());
    }

    #[test]
    fn masks_secret_headers() {
        let show = |name: HeaderName, value: &'static str, secrets: bool| {
            display_value(&name, &HeaderValue::from_static(value), secrets)
        };
        assert_eq!(
            show(header::SET_COOKIE, "sid=abc123; Path=/; HttpOnly", false),
            "sid=****; Path=/; HttpOnly"
        );
        assert_eq!(show(header::SET_COOKIE, "abc123", false), "****");
        assert_eq!(
            show(header::SET_COOKIE, "sid=abc123; Path=/", true),
            "sid=abc123; Path=/"
        );
        assert_eq!(show(header::COOKIE, "a=1; b=2", false), "****");
        assert_eq!(show(header::AUTHORIZATION, "Bearer t0ken", false), "Bearer ****");
        assert_eq!(show(header::CONTENT_TYPE, "text/plain", false), "text/plain");
    }

    #[test]
    fn text_mimes() {
        assert!(is_text_mime("text/html; charset=utf-8"));
        assert!(is_text_mime("application/atom+xml"));
        assert!(!is_text_mime("image/png"));
    }
}

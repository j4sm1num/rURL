// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

//! Error type and the mapping of errors to stable process exit codes.

use std::fmt;
use std::io;

/// Stage of a request at which a timeout fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Connect,
    Tls,
    Proxy,
    Response,
    Read,
    Total,
}

impl fmt::Display for Stage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Stage::Connect => "connect",
            Stage::Tls => "TLS handshake",
            Stage::Proxy => "proxy handshake",
            Stage::Response => "waiting for response headers",
            Stage::Read => "reading response body (idle)",
            Stage::Total => "request (total timeout)",
        })
    }
}

/// Every failure rurl can report. Each variant maps to a documented exit code.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Usage(String),

    #[error("invalid URL '{url}': {reason}")]
    InvalidUrl { url: String, reason: String },

    #[error("could not resolve host '{host}': {source}")]
    Dns { host: String, source: io::Error },

    #[error("failed to connect to {target}: {source}")]
    Connect { target: String, source: io::Error },

    #[error("TLS error with '{host}': {message}")]
    Tls { host: String, message: String },

    #[error("timed out during {0}")]
    Timeout(Stage),

    #[error("proxy error: {0}")]
    Proxy(String),

    #[error("too many redirects (limit is {0}); raise it with --max-redirects")]
    TooManyRedirects(usize),

    #[error("refusing redirect from {from} to {to}: {reason}")]
    Redirect {
        from: String,
        to: String,
        reason: String,
    },

    #[error("HTTP protocol error: {0}")]
    Protocol(String),

    #[error("{context}: {source}")]
    Io { context: String, source: io::Error },

    #[error("failed to decode response body: {0}")]
    Decode(String),

    #[error("{0}")]
    LimitExceeded(String),

    #[error("interrupted")]
    Interrupted,

    /// The reader of our stdout went away (e.g. `rurl ... | head`). Not a failure.
    #[error("broken pipe")]
    BrokenPipe,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Documented exit codes.
pub mod exit {
    pub const OK: u8 = 0;
    pub const GENERIC: u8 = 1;
    pub const USAGE: u8 = 2;
    pub const HTTP_3XX: u8 = 3;
    pub const HTTP_4XX: u8 = 4;
    pub const HTTP_5XX: u8 = 5;
    pub const NETWORK: u8 = 6;
    pub const TLS: u8 = 7;
    pub const TIMEOUT: u8 = 8;
    pub const REDIRECT: u8 = 9;
    pub const LIMIT: u8 = 10;
    pub const INTERRUPTED: u8 = 130;
}

impl Error {
    pub fn usage(msg: impl Into<String>) -> Self {
        Error::Usage(msg.into())
    }

    pub fn io(context: impl Into<String>, source: io::Error) -> Self {
        // A closed stdout is reported separately so callers can exit quietly.
        if source.kind() == io::ErrorKind::BrokenPipe {
            return Error::BrokenPipe;
        }
        Error::Io {
            context: context.into(),
            source,
        }
    }

    pub fn exit_code(&self) -> u8 {
        match self {
            Error::Usage(_) | Error::InvalidUrl { .. } => exit::USAGE,
            Error::Dns { .. } | Error::Connect { .. } | Error::Proxy(_) => exit::NETWORK,
            Error::Tls { .. } => exit::TLS,
            Error::Timeout(_) => exit::TIMEOUT,
            Error::TooManyRedirects(_) | Error::Redirect { .. } => exit::REDIRECT,
            Error::LimitExceeded(_) => exit::LIMIT,
            Error::Interrupted => exit::INTERRUPTED,
            Error::BrokenPipe => exit::OK,
            Error::Protocol(_) | Error::Io { .. } | Error::Decode(_) => exit::GENERIC,
        }
    }

    /// An actionable suggestion shown below the error message.
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            Error::Tls { message, .. } if message.contains("--pin") => {
                Some("the server's key changed or the pin is wrong; verify the pin out-of-band")
            }
            Error::Tls { message, .. } if message.contains("certificate") => Some(
                "if the server uses a private CA, pass it with --verify=<ca.pem> \
                 (do not disable verification)",
            ),
            Error::Redirect { reason, .. } if reason.contains("downgrade") => {
                Some("re-run with --allow-insecure-redirect if you trust this redirect")
            }
            Error::Timeout(Stage::Read) => Some("raise --read-timeout, or pass 0 to disable it"),
            Error::Timeout(Stage::Connect) => Some("raise --connect-timeout"),
            Error::Dns { .. } => Some("check the host name, or pin an address with --resolve"),
            _ => None,
        }
    }

    /// Whether the failure happened before the server produced a response and
    /// is plausibly transient, so the request may be retried.
    pub fn is_retryable(&self) -> bool {
        match self {
            Error::Connect { .. } => true,
            Error::Timeout(stage) => matches!(stage, Stage::Connect | Stage::Tls | Stage::Response),
            Error::Protocol(msg) => {
                msg.contains("connection closed")
                    || msg.contains("connection reset")
                    || msg.contains("incomplete message")
            }
            Error::Dns { source, .. } => source.kind() == io::ErrorKind::TimedOut,
            _ => false,
        }
    }
}

impl From<hyper::Error> for Error {
    fn from(err: hyper::Error) -> Self {
        Error::Protocol(error_chain(&err))
    }
}

/// Render an error together with all its sources: `outer: inner: innermost`.
pub fn error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut out = err.to_string();
    let mut current = err.source();
    while let Some(src) = current {
        let s = src.to_string();
        if !out.contains(&s) {
            out.push_str(": ");
            out.push_str(&s);
        }
        current = src.source();
    }
    out
}

/// Convert an I/O error that occurred while reading the response body into
/// the appropriate [`Error`], unwrapping hyper and TLS errors.
pub fn classify_body_error(err: io::Error) -> Error {
    if let Some(inner) = err.get_ref() {
        if let Some(h) = inner.downcast_ref::<hyper::Error>() {
            return Error::Protocol(error_chain(h));
        }
        if let Some(t) = inner.downcast_ref::<rustls::Error>() {
            return Error::Tls {
                host: "server".into(),
                message: t.to_string(),
            };
        }
    }
    match err.kind() {
        io::ErrorKind::BrokenPipe => Error::BrokenPipe,
        io::ErrorKind::InvalidData => Error::Decode(err.to_string()),
        _ => Error::io("error while receiving the response body", err),
    }
}

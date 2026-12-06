// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

//! Command-line definition (clap derive).

use std::path::PathBuf;
use std::time::Duration;

use clap::{ArgAction, Parser, ValueEnum};

const AFTER_HELP: &str = "\
REQUEST ITEMS:
  Name:Value        request header            (X-Api-Key:abc)
  Name:             remove a default header   (User-Agent:)
  Name;             header with empty value   (X-Empty;)
  key==value        URL query parameter       (q==rust)
  key=value         string field (JSON or form)
  key:=json         raw JSON field            (n:=1  tags:='[\"a\"]')
  key=@file         string field read from a file
  key:=@file.json   raw JSON field read from a file
  field@path        file upload, implies --multipart  (avatar@me.png;type=image/png)
  Use '\\' to escape a separator character.

EXAMPLES:
  rurl example.org/api
  rurl POST :8080/users name=Ann age:=31 X-Trace:1
  rurl -f POST httpbin.org/post comment='hello'
  rurl -d https://example.org/file.iso
  rurl -v --follow --timeout 30s example.org

EXIT CODES:
  0 ok, 1 error, 2 usage, 3/4/5 HTTP 3xx/4xx/5xx (with --check-status),
  6 DNS/connect/proxy, 7 TLS, 8 timeout, 9 redirect, 10 size limit, 130 interrupted";

/// A safe, fast and reliable command-line HTTP client.
#[derive(Parser, Debug, Clone)]
#[command(
    name = "rurl",
    version,
    about,
    disable_help_flag = true,
    // Config-file defaults come first in argv; a later occurrence on the
    // command line must override them instead of being a usage error.
    args_override_self = true,
    after_help = AFTER_HELP,
    max_term_width = 100
)]
pub struct Args {
    /// `[METHOD] URL [REQUEST_ITEM ...]`
    #[arg(required = true, num_args = 1.., value_name = "ARGS")]
    pub args: Vec<String>,

    // ---- Request body -------------------------------------------------
    /// Serialize data items as a JSON object (default)
    #[arg(short = 'j', long, help_heading = "Body", conflicts_with_all = ["form", "multipart", "raw"])]
    pub json: bool,

    /// Serialize data items as an URL-encoded form
    #[arg(short = 'f', long, help_heading = "Body", conflicts_with_all = ["multipart", "raw"])]
    pub form: bool,

    /// Send data items as multipart/form-data
    #[arg(long, help_heading = "Body", conflicts_with = "raw")]
    pub multipart: bool,

    /// Send a raw body: a string, '@file', or '@-' for stdin (streamed)
    #[arg(long, value_name = "DATA", help_heading = "Body")]
    pub raw: Option<String>,

    // ---- Output ----------------------------------------------------------
    /// What to print: H request headers, B request body, h response headers, b response body
    #[arg(short = 'p', long, value_name = "WHAT", help_heading = "Output")]
    pub print: Option<String>,

    /// Print only the response headers (same as --print=h)
    #[arg(short = 'h', long, help_heading = "Output", conflicts_with = "body")]
    pub headers: bool,

    /// Print only the response body (same as --print=b)
    #[arg(short = 'b', long, help_heading = "Output")]
    pub body: bool,

    /// Print the whole exchange and connection details (same as --print=HBhb)
    #[arg(short = 'v', long, help_heading = "Output")]
    pub verbose: bool,

    /// Do not print anything except errors
    #[arg(short = 'q', long, help_heading = "Output", conflicts_with = "verbose")]
    pub quiet: bool,

    /// Formatting of the output (default: all on a terminal, none otherwise)
    #[arg(long, value_enum, help_heading = "Output")]
    pub pretty: Option<Pretty>,

    /// Do not mask Authorization, Cookie and similar headers in printed output
    #[arg(long, help_heading = "Output")]
    pub show_secrets: bool,

    /// Print a timing breakdown (DNS, connect, TLS, first byte, total) to stderr
    #[arg(long, help_heading = "Output")]
    pub timing: bool,

    // ---- Downloads ---------------------------------------------------------
    /// Write the response body to FILE, or to stdout with '-' (refuses to replace a file without --overwrite)
    #[arg(short = 'o', long, value_name = "FILE", help_heading = "Download")]
    pub output: Option<PathBuf>,

    /// Download the body to a file named after Content-Disposition or the URL
    #[arg(short = 'd', long, help_heading = "Download")]
    pub download: bool,

    /// Resume an interrupted download (requires --output)
    #[arg(
        short = 'c',
        long = "continue",
        help_heading = "Download",
        requires = "output"
    )]
    pub resume: bool,

    /// Allow replacing an existing output file
    #[arg(long, help_heading = "Download")]
    pub overwrite: bool,

    /// Abort if the response body is larger than SIZE (e.g. 10M, 2G)
    #[arg(long, value_name = "SIZE", value_parser = parse_size, help_heading = "Download")]
    pub max_filesize: Option<u64>,

    /// Abort if the decompressed body exceeds SIZE (default: 1G on a terminal)
    #[arg(long, value_name = "SIZE", value_parser = parse_size, help_heading = "Download")]
    pub max_decoded_size: Option<u64>,

    /// Abort if decompressed/compressed ratio exceeds N once past 64 MiB (0 = off)
    #[arg(long, value_name = "N", default_value_t = 1000, help_heading = "Download")]
    pub max_compression_ratio: u64,

    /// Do not request or decode compressed responses
    #[arg(long, help_heading = "Download")]
    pub no_decompress: bool,

    // ---- Network ---------------------------------------------------------
    /// Follow redirects
    #[arg(short = 'F', long, help_heading = "Network")]
    pub follow: bool,

    /// Maximum number of redirects to follow
    #[arg(long, value_name = "N", default_value_t = 10, help_heading = "Network")]
    pub max_redirects: usize,

    /// Allow following a redirect from https to http
    #[arg(long, help_heading = "Network")]
    pub allow_insecure_redirect: bool,

    /// Total time limit for the whole operation (e.g. 30s, 2m)
    #[arg(long, value_name = "DURATION", value_parser = parse_duration, help_heading = "Network")]
    pub timeout: Option<Duration>,

    /// Time limit for DNS + TCP connect (+ proxy CONNECT), and separately for the TLS handshake
    #[arg(long, value_name = "DURATION", value_parser = parse_duration, default_value = "10s", help_heading = "Network")]
    pub connect_timeout: Duration,

    /// Maximum idle time while waiting for response data (0 = no limit)
    #[arg(long, value_name = "DURATION", value_parser = parse_duration, default_value = "60s", help_heading = "Network")]
    pub read_timeout: Duration,

    /// Use HTTP/1.1 only
    #[arg(long = "http1.1", help_heading = "Network", conflicts_with_all = ["http2", "http2_prior_knowledge"])]
    pub http1: bool,

    /// Use HTTP/2 only (negotiated with ALPN over TLS)
    #[arg(
        long = "http2",
        help_heading = "Network",
        conflicts_with = "http2_prior_knowledge"
    )]
    pub http2: bool,

    /// Use HTTP/2 without negotiation (also for plain http://)
    #[arg(long = "http2-prior-knowledge", help_heading = "Network")]
    pub http2_prior_knowledge: bool,

    /// Use ADDR for HOST:PORT instead of DNS (repeatable)
    #[arg(long, value_name = "HOST:PORT:ADDR", action = ArgAction::Append, help_heading = "Network")]
    pub resolve: Vec<String>,

    /// Resolve names to IPv4 addresses only
    #[arg(short = '4', long, help_heading = "Network", conflicts_with = "ipv6")]
    pub ipv4: bool,

    /// Resolve names to IPv6 addresses only
    #[arg(short = '6', long, help_heading = "Network")]
    pub ipv6: bool,

    /// HTTP proxy URL (overrides `http_proxy`, `https_proxy`, `all_proxy`)
    #[arg(long, value_name = "URL", help_heading = "Network")]
    pub proxy: Option<String>,

    /// Ignore proxy settings from the environment
    #[arg(long, help_heading = "Network", conflicts_with = "proxy")]
    pub no_proxy: bool,

    /// Scheme used when the URL has none
    #[arg(long, value_enum, default_value_t = Scheme::Https, help_heading = "Network")]
    pub default_scheme: Scheme,

    // ---- TLS ---------------------------------------------------------------
    /// Certificate verification: yes, no, or a path to a PEM CA bundle
    #[arg(long, value_name = "yes|no|PATH", default_value = "yes", help_heading = "TLS")]
    pub verify: String,

    /// Client certificate (PEM; may also contain the key)
    #[arg(long, value_name = "FILE", help_heading = "TLS")]
    pub cert: Option<PathBuf>,

    /// Private key for --cert (PEM)
    #[arg(long, value_name = "FILE", help_heading = "TLS", requires = "cert")]
    pub cert_key: Option<PathBuf>,

    /// Minimum TLS version
    #[arg(long, value_enum, default_value_t = TlsVersion::V1_2, help_heading = "TLS")]
    pub tls_min: TlsVersion,

    /// Pin the server public key: sha256//BASE64 of the SPKI (repeatable)
    #[arg(long, value_name = "PIN", action = ArgAction::Append, help_heading = "TLS")]
    pub pin: Vec<String>,

    // ---- Authentication ----------------------------------------------------
    /// Credentials: USER[:PASS] (prompts for a missing password), TOKEN for bearer, or @FILE
    #[arg(
        short = 'a',
        long,
        value_name = "CREDS",
        env = "RURL_AUTH",
        hide_env_values = true,
        help_heading = "Authentication"
    )]
    pub auth: Option<String>,

    /// Authentication scheme
    #[arg(short = 'A', long, value_enum, default_value_t = AuthType::Basic, help_heading = "Authentication")]
    pub auth_type: AuthType,

    /// Take credentials from ~/.netrc (or $NETRC) when --auth is not given
    #[arg(long, help_heading = "Authentication")]
    pub netrc: bool,

    // ---- Reliability ------------------------------------------------------
    /// Retry transient failures up to N times (idempotent methods only)
    #[arg(long, value_name = "N", default_value_t = 0, help_heading = "Reliability")]
    pub retry: u32,

    /// Also retry non-idempotent methods (when the body can be replayed)
    #[arg(long, help_heading = "Reliability", requires = "retry")]
    pub retry_all: bool,

    /// Upper bound for the total time spent waiting between retries
    #[arg(long, value_name = "DURATION", value_parser = parse_duration, default_value = "60s", help_heading = "Reliability")]
    pub retry_max_time: Duration,

    /// Exit with 3/4/5 for 3xx/4xx/5xx responses
    #[arg(long, help_heading = "Reliability")]
    pub check_status: bool,

    // ---- Misc ------------------------------------------------------------
    /// Build and print the request without sending it
    #[arg(long, help_heading = "Misc")]
    pub offline: bool,

    /// Do not read the configuration file
    #[arg(long, help_heading = "Misc")]
    pub ignore_config: bool,

    /// Print help
    #[arg(long, action = ArgAction::Help, help_heading = "Misc")]
    pub help: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Pretty {
    All,
    Colors,
    Format,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Scheme {
    Http,
    Https,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TlsVersion {
    #[value(name = "1.2")]
    V1_2,
    #[value(name = "1.3")]
    V1_3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AuthType {
    Basic,
    Bearer,
}

/// Parse `30s`, `1m30s`, `1h 5m`, `500ms`, `1.5s` or a bare number of seconds (`2.5`).
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let invalid = |why: &str| format!("invalid duration '{s}': {why}");
    if let Ok(secs) = s.parse::<f64>() {
        return Duration::try_from_secs_f64(secs).map_err(|e| invalid(&e.to_string()));
    }
    let mut total = Duration::ZERO;
    let mut rest = s;
    if rest.is_empty() {
        return Err(invalid("empty"));
    }
    while !rest.is_empty() {
        let num_len = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .ok_or_else(|| invalid("missing unit (use ms, s, m, h or d)"))?;
        let (num, after) = rest.split_at(num_len);
        let unit_len = after
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(after.len());
        let (unit, after) = after.split_at(unit_len);
        let value: f64 = num.parse().map_err(|_| invalid("bad number"))?;
        let scale = match unit {
            "ms" => 0.001,
            "s" | "sec" | "secs" => 1.0,
            "m" | "min" | "mins" => 60.0,
            "h" | "hr" | "hrs" => 3600.0,
            "d" | "day" | "days" => 86_400.0,
            other => return Err(invalid(&format!("unknown unit '{other}'"))),
        };
        let part = Duration::try_from_secs_f64(value * scale).map_err(|e| invalid(&e.to_string()))?;
        total = total.checked_add(part).ok_or_else(|| invalid("too large"))?;
        rest = after.trim_start();
    }
    Ok(total)
}

/// Parse a byte size: `1024`, `512k`, `10M`, `2G`, `1T` (binary multiples; `KiB`/`MB` spellings accepted).
pub fn parse_size(s: &str) -> Result<u64, String> {
    let t = s.trim();
    let split = t
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let num: f64 = num.parse().map_err(|_| format!("invalid size '{s}'"))?;
    let mult: u64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        "t" | "tb" | "tib" => 1 << 40,
        other => return Err(format!("invalid size unit '{other}' in '{s}'")),
    };
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    let bytes = num * mult as f64;
    if !bytes.is_finite() || !(0.0..=1.8e19).contains(&bytes) {
        return Err(format!("size out of range: '{s}'"));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(bytes as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("1024"), Ok(1024));
        assert_eq!(parse_size("1k"), Ok(1024));
        assert_eq!(parse_size("10M"), Ok(10 << 20));
        assert_eq!(parse_size("1.5GiB"), Ok(3 << 29));
        assert!(parse_size("ten").is_err());
        assert!(parse_size("5Q").is_err());
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("30s"), Ok(Duration::from_secs(30)));
        assert_eq!(parse_duration("2.5"), Ok(Duration::from_millis(2500)));
        assert_eq!(parse_duration("1m 30s"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("1m30s"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("500ms"), Ok(Duration::from_millis(500)));
        assert_eq!(parse_duration("1.5s"), Ok(Duration::from_millis(1500)));
        assert_eq!(parse_duration("2h"), Ok(Duration::from_secs(7200)));
        assert!(parse_duration("-1").is_err());
        assert!(parse_duration("").is_err());
        assert!(parse_duration("10").is_ok());
        assert!(parse_duration("10x").is_err());
        assert!(parse_duration("s").is_err());
        assert!(parse_duration("1e400s").is_err());
    }

    #[test]
    fn clap_definition_is_valid() {
        use clap::CommandFactory;
        Args::command().debug_assert();
    }

    #[test]
    fn later_options_override_earlier_ones() {
        let args = Args::try_parse_from([
            "rurl",
            "--timeout=30s",
            "--follow",
            "--pin=sha256//a",
            "--timeout=5s",
            "--follow",
            "--pin=sha256//b",
            "example.org",
        ])
        .unwrap();
        assert_eq!(args.timeout, Some(Duration::from_secs(5)));
        assert!(args.follow);
        assert_eq!(args.pin, ["sha256//a", "sha256//b"]);
    }
}

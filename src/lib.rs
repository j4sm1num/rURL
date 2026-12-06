// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! rurl — a safe, fast and reliable command-line HTTP client.
//!
//! The binary (`main.rs`) is a thin wrapper around [`run`].

#![forbid(unsafe_code)]

pub mod cli;
pub mod client;
pub mod error;
pub mod net;
pub mod output;
pub mod request;
pub mod response;

use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant, SystemTime};

use http::header::{self, HeaderValue};
use http::{Method, StatusCode};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use url::Url;

pub use cli::Args;
use cli::url as urlx;
use client::timing::Timings;
use client::{Client, Exchange, redirect, retry};
use error::exit;
pub use error::{Error, Result};
use net::connector::{ConnInfo, Connector, HttpPref};
use net::dns::{Family, Resolver};
use net::proxy::ProxySettings;
use net::tls::{self, Alpn, TlsOptions, Verify};
use output::printer::{Dest, Flow, PrintSet, Printer};
use output::progress::Progress;
use request::RequestSpec;
use response::download::{self, Download, NamePolicy, ResumeState};
use response::{Limits, decode};

/// Default cap for decoded bodies printed to a terminal.
const TTY_DECODED_LIMIT: u64 = 1 << 30;
/// Upper bound for a single server-requested `Retry-After` wait.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(300);

/// Run one invocation. Returns the process exit code.
pub async fn run(args: Args) -> Result<u8> {
    let stdout_tty = std::io::stdout().is_terminal();
    let set = PrintSet::from_args(&args, stdout_tty)?;
    let spec = request::build(&args)?;
    let mut printer = Printer::new(set, args.pretty, args.show_secrets);

    let verify = Verify::parse(&args.verify);
    if verify == Verify::Insecure {
        output::warn(
            "TLS certificate verification is DISABLED (--verify=no); the connection can be intercepted",
        );
    }

    if args.offline {
        let mut headers = spec.headers.clone();
        if let Some(c) = &spec.credentials {
            headers.insert(header::AUTHORIZATION, c.header_value()?);
        }
        let parts = output::printer::offline_head(&spec.method, &spec.url, &headers)?;
        printer.request_head(&parts)?;
        printer.request_body(&spec.body, &headers)?;
        printer.flush()?;
        return Ok(exit::OK);
    }

    // Validate download targets before any network I/O.
    let download_mode = args.download || args.output.is_some();
    let mut resume: Option<ResumeState> = None;
    if let Some(out) = &args.output {
        if args.resume && download::is_direct_target(out) {
            return Err(Error::usage(format!(
                "--continue needs a regular file, not '{}'",
                out.display()
            )));
        }
        if args.resume {
            if std::fs::symlink_metadata(out).is_ok() && !args.overwrite {
                return Err(Error::usage(format!(
                    "'{}' already exists; nothing to resume (use --overwrite to download again)",
                    out.display()
                )));
            }
            resume = download::resume_state(out);
        } else {
            download::check_output_target(out, args.overwrite)?;
        }
    }

    let mut client = build_client(&args, &spec, verify)?;
    let started = Instant::now();
    let (exchange, mut timings, final_url, final_method) =
        perform(&args, &spec, &mut client, &mut printer, resume.as_ref()).await?;

    let (parts, body) = exchange.response.into_parts();
    let status = parts.status;
    let headers = &parts.headers;
    let resume_complete = resume.is_some() && status == StatusCode::RANGE_NOT_SATISFIABLE;
    let save = download_mode && (status.is_success() || resume_complete);

    let head_dest = if download_mode { Dest::Stderr } else { Dest::Stdout };
    printer.response_head(head_dest, status, parts.version, headers)?;

    let has_body = final_method != Method::HEAD
        && !status.is_informational()
        && status != StatusCode::NO_CONTENT
        && status != StatusCode::NOT_MODIFIED;
    let content_length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let read_timeout = (!args.read_timeout.is_zero()).then_some(args.read_timeout);

    if save {
        save_body(
            &args,
            &final_url,
            headers,
            body,
            content_length,
            resume.as_ref(),
            status,
            read_timeout,
        )
        .await?;
    } else if has_body && printer.set.resp_body {
        if download_mode {
            output::warn(&format!(
                "not saving the response body: the server returned {status}"
            ));
        }
        print_body(
            &args,
            &spec,
            &mut printer,
            headers,
            body,
            content_length,
            read_timeout,
        )
        .await?;
    }
    printer.flush()?;

    timings.total = Some(started.elapsed());
    if args.timing {
        eprintln!("timing:\n{}", timings.report());
    }

    let code = if args.check_status || (download_mode && !save) {
        status_exit_code(status)
    } else {
        exit::OK
    };
    if code != exit::OK && !args.quiet && !printer.set.resp_head {
        output::warn(&format!("HTTP {status}"));
    }
    Ok(code)
}

fn status_exit_code(status: StatusCode) -> u8 {
    match status.as_u16() {
        300..=399 => exit::HTTP_3XX,
        400..=499 => exit::HTTP_4XX,
        500..=599 => exit::HTTP_5XX,
        _ => exit::OK,
    }
}

fn build_client(args: &Args, spec: &RequestSpec, verify: Verify) -> Result<Client> {
    let family = if args.ipv4 {
        Family::V4
    } else if args.ipv6 {
        Family::V6
    } else {
        Family::Any
    };
    let resolver = Resolver::new(&args.resolve, family)?;
    let proxies = if args.no_proxy {
        ProxySettings::none()
    } else if let Some(p) = &args.proxy {
        ProxySettings::explicit(p)?
    } else {
        ProxySettings::from_env()?
    };
    let pref = if args.http1 {
        HttpPref::Http1
    } else if args.http2_prior_knowledge {
        HttpPref::Http2PriorKnowledge
    } else if args.http2 {
        if spec.url.scheme() == "http" {
            output::warn("--http2 is negotiated over TLS; for plain http:// use --http2-prior-knowledge");
            HttpPref::Http1
        } else {
            HttpPref::Http2
        }
    } else {
        HttpPref::Auto
    };
    let alpn = match pref {
        HttpPref::Auto => Alpn::Any,
        HttpPref::Http1 => Alpn::Http1Only,
        HttpPref::Http2 | HttpPref::Http2PriorKnowledge => Alpn::Http2Only,
    };
    let tls_options = TlsOptions {
        verify,
        client_cert: args.cert.clone(),
        client_key: args.cert_key.clone(),
        min_version: args.tls_min,
        pins: tls::parse_pins(&args.pin)?,
        alpn,
    };
    let connector = Connector::new(resolver, proxies, tls_options, args.connect_timeout, pref);
    let read_timeout = (!args.read_timeout.is_zero()).then_some(args.read_timeout);
    Ok(Client::new(connector, read_timeout))
}

fn describe_connection(info: &ConnInfo, reused: bool) {
    if reused {
        output::note(&format!("Reusing connection to {}", info.peer));
        return;
    }
    let via = info
        .proxy
        .as_ref()
        .map(|p| format!(" via proxy {p}"))
        .unwrap_or_default();
    output::note(&format!("Connected to {}{via}", info.peer));
    if let Some(t) = &info.tls {
        output::note(&format!(
            "TLS {} {} ALPN {}",
            t.version,
            t.cipher,
            t.alpn.as_deref().unwrap_or("none")
        ));
    }
}

/// Send the request, following redirects and retrying transient failures.
async fn perform(
    args: &Args,
    spec: &RequestSpec,
    client: &mut Client,
    printer: &mut Printer,
    resume: Option<&ResumeState>,
) -> Result<(Exchange, Timings, Url, Method)> {
    let mut url = spec.url.clone();
    let mut method = spec.method.clone();
    let mut headers = spec.headers.clone();
    let mut send_body = !spec.body.is_empty();
    let mut redirects = 0usize;
    let mut attempt: u32 = 0;
    let mut waited = Duration::ZERO;

    loop {
        let mut hop_headers = headers.clone();
        // Credentials only ever go to the origin they were given for.
        if let Some(c) = &spec.credentials
            && urlx::same_origin(&spec.url, &url)
        {
            hop_headers.insert(header::AUTHORIZATION, c.header_value()?);
        }
        if let Some(r) = resume {
            let range = HeaderValue::from_str(&format!("bytes={}-", r.offset))
                .map_err(|_| Error::usage("invalid range"))?;
            hop_headers.insert(header::RANGE, range);
            if let Some(v) = r.validator.as_deref().and_then(|v| HeaderValue::from_str(v).ok()) {
                hop_headers.insert(header::IF_RANGE, v);
            }
        }
        let body = if send_body {
            // Streamed bodies of known size (files, multipart) get an exact
            // Content-Length instead of chunked encoding.
            if let Some(len) = spec.body.len() {
                hop_headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
            }
            spec.body.make_body()?
        } else {
            request::body::BodySource::Empty.make_body()?
        };

        let mut timings = Timings::default();
        let verbose = args.verbose;
        let result = client
            .send(
                &url,
                &method,
                hop_headers,
                body,
                &mut timings,
                |parts, info, reused| {
                    if verbose {
                        describe_connection(info, reused);
                    }
                    printer.request_head(parts)?;
                    if send_body {
                        printer.request_body(&spec.body, &parts.headers)?;
                    }
                    Ok(())
                },
            )
            .await;

        let can_retry = attempt < args.retry
            && (retry::is_idempotent(&method) || args.retry_all)
            && (!send_body || spec.body.is_replayable());

        let exchange = match result {
            Ok(ex) => ex,
            Err(e) if can_retry && e.is_retryable() => {
                let delay = retry::backoff(attempt);
                if waited.saturating_add(delay) > args.retry_max_time {
                    return Err(e);
                }
                attempt += 1;
                output::warn(&format!(
                    "{e}; retrying in {:.1}s ({attempt}/{})",
                    delay.as_secs_f64(),
                    args.retry
                ));
                tokio::time::sleep(delay).await;
                waited = waited.saturating_add(delay);
                continue;
            }
            Err(e) => return Err(e),
        };

        let status = exchange.response.status();
        if can_retry && retry::status_is_retryable(status) {
            let delay = retry::retry_after(exchange.response.headers(), SystemTime::now())
                .map_or_else(|| retry::backoff(attempt), |d| d.min(MAX_RETRY_AFTER));
            if waited.saturating_add(delay) <= args.retry_max_time {
                if args.verbose {
                    printer.response_head(
                        Dest::Stdout,
                        status,
                        exchange.response.version(),
                        exchange.response.headers(),
                    )?;
                }
                attempt += 1;
                output::warn(&format!(
                    "HTTP {status}; retrying in {:.1}s ({attempt}/{})",
                    delay.as_secs_f64(),
                    args.retry
                ));
                drain(exchange.response.into_body()).await;
                tokio::time::sleep(delay).await;
                waited = waited.saturating_add(delay);
                continue;
            }
        }

        if args.follow
            && let Some(hop) = redirect::next_hop(
                status,
                &method,
                &url,
                exchange.response.headers().get(header::LOCATION),
                args.allow_insecure_redirect,
            )?
        {
            if redirects >= args.max_redirects {
                return Err(Error::TooManyRedirects(args.max_redirects));
            }
            if args.verbose {
                printer.response_head(
                    Dest::Stdout,
                    status,
                    exchange.response.version(),
                    exchange.response.headers(),
                )?;
            }
            drain(exchange.response.into_body()).await;
            if !hop.keep_body {
                send_body = false;
                redirect::strip_body_headers(&mut headers);
            } else if send_body && !spec.body.is_replayable() {
                return Err(Error::Redirect {
                    from: urlx::redact(&url),
                    to: urlx::redact(&hop.url),
                    reason: "the request body was streamed from stdin and cannot be re-sent".into(),
                });
            }
            if !urlx::same_origin(&url, &hop.url) {
                redirect::strip_sensitive(&mut headers);
            }
            url = hop.url;
            method = hop.method;
            redirects += 1;
            attempt = 0;
            continue;
        }

        return Ok((exchange, timings, url, method));
    }
}

/// Read and discard a small body so the connection can be reused.
async fn drain(mut body: Incoming) {
    let work = async {
        let mut seen = 0usize;
        while let Some(Ok(frame)) = body.frame().await {
            if let Some(d) = frame.data_ref() {
                seen = seen.saturating_add(d.len());
                if seen > 64 * 1024 {
                    break;
                }
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(1), work).await;
}

async fn print_body(
    args: &Args,
    spec: &RequestSpec,
    printer: &mut Printer,
    headers: &http::HeaderMap,
    body: Incoming,
    content_length: Option<u64>,
    read_timeout: Option<Duration>,
) -> Result<()> {
    let encodings = if spec.decompress {
        match decode::parse_encodings(headers)? {
            Some(e) => e,
            None => {
                output::warn("unsupported Content-Encoding; showing the body as received");
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    if encodings.is_empty()
        && let (Some(max), Some(len)) = (args.max_filesize, content_length)
        && len > max
    {
        return Err(Error::LimitExceeded(format!(
            "response body is {len} bytes, above --max-filesize {max}"
        )));
    }
    let tty_default = printer.stdout_is_tty().then_some(TTY_DECODED_LIMIT);
    let max_bytes = [args.max_filesize, args.max_decoded_size.or(tty_default)]
        .into_iter()
        .flatten()
        .min();
    let limits = Limits {
        max_bytes,
        max_ratio: if encodings.is_empty() {
            0
        } else {
            args.max_compression_ratio
        },
        read_timeout,
    };
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let raw = Arc::new(AtomicU64::new(0));
    let reader = decode::reader(body, &encodings, raw.clone());
    let mut sink = printer.body_sink(content_type.as_deref());
    response::pump(reader, &raw, limits, |chunk| sink.write_chunk(chunk)).await?;
    sink.finish()
}

#[allow(clippy::too_many_arguments)]
async fn save_body(
    args: &Args,
    url: &Url,
    headers: &http::HeaderMap,
    body: Incoming,
    content_length: Option<u64>,
    resume: Option<&ResumeState>,
    status: StatusCode,
    read_timeout: Option<Duration>,
) -> Result<()> {
    let (target, policy) = match &args.output {
        Some(p) if download::is_direct_target(p) => {
            return save_direct(args, p, body, content_length, read_timeout).await;
        }
        Some(p) => (p.clone(), NamePolicy::Exact),
        None => (
            PathBuf::from(download::choose_filename(headers, url)),
            NamePolicy::Unique,
        ),
    };

    // Work out where the data starts.
    let mut append_from = None;
    let mut total = content_length;
    if let Some(r) = resume {
        match status {
            StatusCode::PARTIAL_CONTENT => {
                let (start, full) = download::parse_content_range(headers).unwrap_or((None, None));
                if start != Some(r.offset) {
                    return Err(Error::Protocol(format!(
                        "server answered the resume request with an unexpected range (wanted bytes {}-)",
                        r.offset
                    )));
                }
                append_from = Some(r.offset);
                total = full.or_else(|| content_length.map(|l| l.saturating_add(r.offset)));
            }
            StatusCode::RANGE_NOT_SATISFIABLE => {
                let full = download::parse_content_range(headers).and_then(|(_, t)| t);
                if full != Some(r.offset) {
                    return Err(Error::Protocol(format!(
                        "cannot resume: server rejected the range (partial file has {} bytes, resource has {})",
                        r.offset,
                        full.map_or_else(|| "unknown".to_owned(), |t| t.to_string())
                    )));
                }
                let dl = Download::start(target, policy, args.overwrite, true, Some(r.offset), None)?;
                let path = dl.commit()?;
                if !args.quiet {
                    eprintln!(
                        "Already complete: '{}'",
                        output::sanitize::sanitize_str(&path.display().to_string())
                    );
                }
                return Ok(());
            }
            _ => output::warn("the server ignored the resume request; downloading from the beginning"),
        }
    }

    if let (Some(max), Some(len)) = (args.max_filesize, total)
        && len > max
    {
        return Err(Error::LimitExceeded(format!(
            "response body is {len} bytes, above --max-filesize {max}"
        )));
    }

    let validator = download::validator(headers);
    let mut dl = Download::start(
        target,
        policy,
        args.overwrite,
        args.resume,
        append_from,
        validator.as_deref(),
    )?;
    let initial = append_from.unwrap_or(0);
    let show_progress = !args.quiet && std::io::stderr().is_terminal();
    let mut progress = Progress::new(total, initial, show_progress);
    let limits = Limits {
        max_bytes: args.max_filesize.map(|m| m.saturating_sub(initial)),
        max_ratio: 0,
        read_timeout,
    };
    let raw = Arc::new(AtomicU64::new(0));
    // Downloads are saved exactly as sent (no Accept-Encoding is requested).
    let reader = decode::reader(body, &[], raw.clone());
    let result = response::pump(reader, &raw, limits, |chunk| {
        dl.write_chunk(chunk)?;
        progress.advance(chunk.len() as u64);
        Ok(Flow::Continue)
    })
    .await;
    progress.clear();
    result?;
    let path = dl.commit()?;
    if !args.quiet {
        eprintln!(
            "Saved to '{}' ({})",
            output::sanitize::sanitize_str(&path.display().to_string()),
            progress.summary()
        );
    }
    Ok(())
}

/// Write the body straight to stdout (`-o -`) or to a device such as
/// `/dev/null`: no partial file, no rename, no fsync.
async fn save_direct(
    args: &Args,
    path: &std::path::Path,
    body: Incoming,
    content_length: Option<u64>,
    read_timeout: Option<Duration>,
) -> Result<()> {
    use std::io::Write as _;

    if let (Some(max), Some(len)) = (args.max_filesize, content_length)
        && len > max
    {
        return Err(Error::LimitExceeded(format!(
            "response body is {len} bytes, above --max-filesize {max}"
        )));
    }
    let to_stdout = path.as_os_str() == "-";
    let mut out = std::io::BufWriter::with_capacity(256 * 1024, download::open_direct(path).await?);
    let show_progress = !args.quiet && std::io::stderr().is_terminal();
    let mut progress = Progress::new(content_length, 0, show_progress);
    let limits = Limits {
        max_bytes: args.max_filesize,
        max_ratio: 0,
        read_timeout,
    };
    let raw = Arc::new(AtomicU64::new(0));
    let reader = decode::reader(body, &[], raw.clone());
    let result = response::pump(reader, &raw, limits, |chunk| {
        out.write_all(chunk)
            .map_err(|e| Error::io(format!("cannot write '{}'", path.display()), e))?;
        progress.advance(chunk.len() as u64);
        Ok(Flow::Continue)
    })
    .await;
    progress.clear();
    result?;
    out.flush()
        .map_err(|e| Error::io(format!("cannot write '{}'", path.display()), e))?;
    if !args.quiet && !to_stdout {
        eprintln!(
            "Wrote {} to '{}'",
            progress.summary(),
            output::sanitize::sanitize_str(&path.display().to_string())
        );
    }
    Ok(())
}

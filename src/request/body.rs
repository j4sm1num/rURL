// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! Request bodies: in-memory, file-backed (streamed), stdin (streamed, not
//! replayable) and multipart (streamed, with an exact Content-Length).

use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::Bytes;
use futures_util::stream::{self, BoxStream, StreamExt, TryStreamExt};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use hyper::body::Frame;
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

use crate::error::{Error, Result};

/// Body type handed to hyper.
pub type ReqBody = UnsyncBoxBody<Bytes, io::Error>;

const READ_CHUNK: usize = 64 * 1024;

#[derive(Debug)]
pub enum BodySource {
    Empty,
    Bytes(Bytes),
    File { path: PathBuf, len: u64 },
    Stdin { consumed: AtomicBool },
    Multipart(Multipart),
}

impl BodySource {
    pub fn stdin() -> Self {
        BodySource::Stdin {
            consumed: AtomicBool::new(false),
        }
    }

    pub fn file(path: &Path) -> Result<Self> {
        let meta =
            std::fs::metadata(path).map_err(|e| Error::io(format!("cannot read '{}'", path.display()), e))?;
        if !meta.is_file() {
            return Err(Error::usage(format!(
                "'{}' is not a regular file",
                path.display()
            )));
        }
        Ok(BodySource::File {
            path: path.to_owned(),
            len: meta.len(),
        })
    }

    pub fn is_empty(&self) -> bool {
        match self {
            BodySource::Empty => true,
            BodySource::Bytes(b) => b.is_empty(),
            _ => false,
        }
    }

    /// Whether the body can be produced again (for retries and 307/308).
    pub fn is_replayable(&self) -> bool {
        !matches!(self, BodySource::Stdin { .. })
    }

    /// Exact length, if known in advance.
    pub fn len(&self) -> Option<u64> {
        match self {
            BodySource::Empty => Some(0),
            BodySource::Bytes(b) => Some(b.len() as u64),
            BodySource::File { len, .. } => Some(*len),
            BodySource::Stdin { .. } => None,
            BodySource::Multipart(m) => Some(m.len()),
        }
    }

    /// In-memory content, for printing with `--print=B`.
    pub fn preview(&self) -> Option<&[u8]> {
        match self {
            BodySource::Bytes(b) => Some(b),
            _ => None,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            BodySource::Empty | BodySource::Bytes(_) => String::new(),
            BodySource::File { path, len } => {
                format!("body streamed from '{}' ({len} bytes)", path.display())
            }
            BodySource::Stdin { .. } => "body streamed from stdin".to_owned(),
            BodySource::Multipart(m) => format!("multipart body ({} bytes)", m.len()),
        }
    }

    /// Produce a fresh body for one request attempt.
    pub fn make_body(&self) -> Result<ReqBody> {
        Ok(match self {
            BodySource::Empty => Empty::new().map_err(|never| match never {}).boxed_unsync(),
            BodySource::Bytes(b) => Full::new(b.clone())
                .map_err(|never| match never {})
                .boxed_unsync(),
            BodySource::File { path, len } => stream_body(file_stream(path.clone(), *len)),
            BodySource::Stdin { consumed } => {
                if consumed.swap(true, Ordering::SeqCst) {
                    return Err(Error::usage(
                        "the request body was read from stdin and cannot be sent again \
                         (needed for a retry or a 307/308 redirect); use --raw @file instead",
                    ));
                }
                let reader = ReaderStream::with_capacity(tokio::io::stdin(), READ_CHUNK);
                stream_body(reader.boxed())
            }
            BodySource::Multipart(m) => stream_body(m.stream()),
        })
    }
}

fn stream_body(s: BoxStream<'static, io::Result<Bytes>>) -> ReqBody {
    BodyExt::boxed_unsync(StreamBody::new(s.map_ok(Frame::data)))
}

/// Stream exactly `len` bytes of a file; a file that shrank while being sent
/// is an error rather than a silently truncated upload.
fn file_stream(path: PathBuf, len: u64) -> BoxStream<'static, io::Result<Bytes>> {
    stream::once(async move {
        let file = tokio::fs::File::open(&path).await?;
        Ok::<_, io::Error>(ReaderStream::with_capacity(file.take(len), READ_CHUNK))
    })
    .try_flatten()
    .chain(stream::once(async { Ok(Bytes::new()) }))
    .scan(0u64, move |sent, item| {
        let out = match item {
            Ok(chunk) if chunk.is_empty() => {
                // End marker: verify the full length was sent.
                if *sent == len {
                    None
                } else {
                    Some(Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("file changed while uploading: sent {sent} of {len} bytes"),
                    )))
                }
            }
            Ok(chunk) => {
                *sent = sent.saturating_add(chunk.len() as u64);
                Some(Ok(chunk))
            }
            Err(e) => Some(Err(e)),
        };
        std::future::ready(Some(out))
    })
    .filter_map(std::future::ready)
    .boxed()
}

// ---- multipart/form-data ---------------------------------------------------

#[derive(Debug, Clone)]
enum Segment {
    Bytes(Bytes),
    File { path: PathBuf, len: u64 },
}

/// A streamed `multipart/form-data` body (RFC 7578).
#[derive(Debug, Clone)]
pub struct Multipart {
    boundary: String,
    segments: Vec<Segment>,
}

impl Multipart {
    pub fn new() -> Result<Self> {
        let mut raw = [0u8; 16];
        getrandom::fill(&mut raw).map_err(|e| Error::Io {
            context: "cannot generate multipart boundary".into(),
            source: io::Error::other(e.to_string()),
        })?;
        let hex = raw.iter().fold(String::with_capacity(32), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        });
        Ok(Multipart {
            boundary: format!("rurl-{hex}"),
            segments: Vec::new(),
        })
    }

    pub fn content_type(&self) -> String {
        format!("multipart/form-data; boundary={}", self.boundary)
    }

    pub fn add_text(&mut self, name: &str, value: &str) {
        let head = format!(
            "--{}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n",
            self.boundary,
            escape_quoted(name)
        );
        self.segments.push(Segment::Bytes(Bytes::from(head)));
        self.segments
            .push(Segment::Bytes(Bytes::copy_from_slice(value.as_bytes())));
        self.segments.push(Segment::Bytes(Bytes::from_static(b"\r\n")));
    }

    pub fn add_file(&mut self, name: &str, path: &Path, mime: Option<&str>) -> Result<()> {
        let meta =
            std::fs::metadata(path).map_err(|e| Error::io(format!("cannot read '{}'", path.display()), e))?;
        if !meta.is_file() {
            return Err(Error::usage(format!(
                "'{}' is not a regular file",
                path.display()
            )));
        }
        let filename = path
            .file_name()
            .map_or_else(|| "file".to_owned(), |f| f.to_string_lossy().into_owned());
        let mime = mime.map_or_else(
            || {
                mime_guess::from_path(path)
                    .first_or_octet_stream()
                    .essence_str()
                    .to_owned()
            },
            str::to_owned,
        );
        if mime.chars().any(char::is_control) {
            return Err(Error::usage(format!(
                "invalid content type '{}'",
                mime.escape_debug()
            )));
        }
        let head = format!(
            "--{}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {mime}\r\n\r\n",
            self.boundary,
            escape_quoted(name),
            escape_quoted(&filename),
        );
        self.segments.push(Segment::Bytes(Bytes::from(head)));
        self.segments.push(Segment::File {
            path: path.to_owned(),
            len: meta.len(),
        });
        self.segments.push(Segment::Bytes(Bytes::from_static(b"\r\n")));
        Ok(())
    }

    /// Append the closing boundary. Must be called once, after all parts.
    #[must_use]
    pub fn finish(mut self) -> Self {
        let tail = format!("--{}--\r\n", self.boundary);
        self.segments.push(Segment::Bytes(Bytes::from(tail)));
        self
    }

    pub fn len(&self) -> u64 {
        self.segments
            .iter()
            .map(|s| match s {
                Segment::Bytes(b) => b.len() as u64,
                Segment::File { len, .. } => *len,
            })
            .fold(0u64, u64::saturating_add)
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    fn stream(&self) -> BoxStream<'static, io::Result<Bytes>> {
        stream::iter(self.segments.clone())
            .map(|seg| match seg {
                Segment::Bytes(b) => stream::once(async move { Ok(b) }).boxed(),
                Segment::File { path, len } => file_stream(path, len),
            })
            .flatten()
            .boxed()
    }

    #[cfg(test)]
    async fn collect(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut s = self.stream();
        while let Some(chunk) = s.next().await {
            out.extend_from_slice(&chunk.unwrap());
        }
        out
    }
}

/// Escape a value placed inside a quoted multipart header parameter, as
/// browsers do (WHATWG HTML: `"` -> %22, CR -> %0D, LF -> %0A).
fn escape_quoted(s: &str) -> String {
    s.replace('"', "%22").replace('\r', "%0D").replace('\n', "%0A")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn escapes_header_params() {
        assert_eq!(escape_quoted("a\"b\r\nc"), "a%22b%0D%0Ac");
    }

    #[tokio::test]
    async fn multipart_length_matches_stream() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(b"hello file").unwrap();
        let mut m = Multipart::new().unwrap();
        m.add_text("name", "Ann");
        m.add_file("doc", f.path(), Some("text/plain")).unwrap();
        let m = m.finish();
        let body = m.collect().await;
        assert_eq!(body.len() as u64, m.len());
        let text = String::from_utf8(body).unwrap();
        assert!(text.contains("name=\"name\"\r\n\r\nAnn\r\n"));
        assert!(text.contains("Content-Type: text/plain\r\n\r\nhello file\r\n"));
        assert!(text.ends_with(&format!("--{}--\r\n", m.boundary)));
    }

    #[tokio::test]
    async fn stdin_body_is_not_replayable() {
        let b = BodySource::stdin();
        assert!(!b.is_replayable());
        assert!(b.make_body().is_ok());
        assert!(b.make_body().is_err());
    }
}

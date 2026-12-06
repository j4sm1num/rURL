// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! Streaming response decoding (gzip, deflate, br, zstd) with a counter of
//! raw (compressed) bytes, used for progress and decompression-bomb checks.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll, ready};

use async_compression::tokio::bufread::{
    BrotliDecoder, DeflateDecoder, GzipDecoder, ZlibDecoder, ZstdDecoder,
};
use futures_util::TryStreamExt;
use http::HeaderMap;
use http::header::CONTENT_ENCODING;
use http_body_util::BodyExt;
use hyper::body::Incoming;
use tokio::io::{AsyncBufRead, AsyncRead, BufReader, ReadBuf};
use tokio_util::io::StreamReader;

use crate::error::{Error, Result};

const MAX_LAYERS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Gzip,
    Deflate,
    Brotli,
    Zstd,
}

/// Parse `Content-Encoding`. Returns `Ok(None)` for an encoding we cannot
/// decode (the body is then passed through untouched).
pub fn parse_encodings(headers: &HeaderMap) -> Result<Option<Vec<Encoding>>> {
    let mut out = Vec::new();
    for value in headers.get_all(CONTENT_ENCODING) {
        let Ok(value) = value.to_str() else {
            return Ok(None);
        };
        for token in value.split(',').map(|t| t.trim().to_ascii_lowercase()) {
            match token.as_str() {
                "" | "identity" => {}
                "gzip" | "x-gzip" => out.push(Encoding::Gzip),
                "deflate" => out.push(Encoding::Deflate),
                "br" => out.push(Encoding::Brotli),
                "zstd" => out.push(Encoding::Zstd),
                _ => return Ok(None),
            }
        }
    }
    if out.len() > MAX_LAYERS {
        return Err(Error::Decode(format!(
            "refusing {} layers of Content-Encoding (limit {MAX_LAYERS})",
            out.len()
        )));
    }
    Ok(Some(out))
}

pub type BodyReader = Pin<Box<dyn AsyncRead + Send>>;

/// Turn a hyper body into an `AsyncRead`, decoding the given encodings
/// (in reverse order of application). `raw` counts bytes off the wire.
pub fn reader(body: Incoming, encodings: &[Encoding], raw: Arc<AtomicU64>) -> BodyReader {
    let stream = body
        .into_data_stream()
        .map_err(io::Error::other)
        .inspect_ok(move |chunk| {
            raw.fetch_add(chunk.len() as u64, Ordering::Relaxed);
        });
    decode_layers(Box::pin(StreamReader::new(stream)), encodings)
}

fn decode_layers(mut r: BodyReader, encodings: &[Encoding]) -> BodyReader {
    for enc in encodings.iter().rev() {
        let buffered = BufReader::with_capacity(64 * 1024, r);
        r = match enc {
            Encoding::Gzip => {
                let mut d = GzipDecoder::new(buffered);
                d.multiple_members(true);
                Box::pin(d)
            }
            Encoding::Deflate => Box::pin(DeflateAuto::Detect(buffered)),
            Encoding::Brotli => Box::pin(BrotliDecoder::new(buffered)),
            Encoding::Zstd => Box::pin(ZstdDecoder::new(buffered)),
        };
    }
    r
}

/// `Content-Encoding: deflate` means zlib-wrapped data (RFC 9110), but some
/// servers send a raw deflate stream. The first bytes tell them apart.
enum DeflateAuto {
    Detect(BufReader<BodyReader>),
    Zlib(ZlibDecoder<BufReader<BodyReader>>),
    Raw(DeflateDecoder<BufReader<BodyReader>>),
    Done,
}

/// Whether `head` starts with a valid zlib header (RFC 1950): method 8,
/// window size at most 32 KiB, and a header checksum divisible by 31.
fn looks_like_zlib(head: &[u8]) -> bool {
    match head {
        [] => true,
        [cmf] => cmf & 0x0f == 8 && cmf >> 4 <= 7,
        [cmf, flg, ..] => {
            cmf & 0x0f == 8 && cmf >> 4 <= 7 && ((u16::from(*cmf) << 8) | u16::from(*flg)) % 31 == 0
        }
    }
}

impl AsyncRead for DeflateAuto {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            match this {
                DeflateAuto::Zlib(d) => return Pin::new(d).poll_read(cx, buf),
                DeflateAuto::Raw(d) => return Pin::new(d).poll_read(cx, buf),
                DeflateAuto::Done => return Poll::Ready(Ok(())),
                DeflateAuto::Detect(r) => {
                    let zlib = looks_like_zlib(ready!(Pin::new(r).poll_fill_buf(cx))?);
                    if let DeflateAuto::Detect(r) = std::mem::replace(this, DeflateAuto::Done) {
                        *this = if zlib {
                            DeflateAuto::Zlib(ZlibDecoder::new(r))
                        } else {
                            DeflateAuto::Raw(DeflateDecoder::new(r))
                        };
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    fn h(v: &str) -> HeaderMap {
        let mut m = HeaderMap::new();
        m.insert(CONTENT_ENCODING, HeaderValue::from_str(v).unwrap());
        m
    }

    #[test]
    fn parses_encodings() {
        assert_eq!(parse_encodings(&h("gzip")).unwrap(), Some(vec![Encoding::Gzip]));
        assert_eq!(
            parse_encodings(&h("deflate, br")).unwrap(),
            Some(vec![Encoding::Deflate, Encoding::Brotli])
        );
        assert_eq!(parse_encodings(&h("identity")).unwrap(), Some(vec![]));
        assert_eq!(parse_encodings(&h("compress")).unwrap(), None);
        assert!(parse_encodings(&h("gzip,gzip,gzip,gzip")).is_err());
        assert_eq!(parse_encodings(&HeaderMap::new()).unwrap(), Some(vec![]));
    }

    #[tokio::test]
    async fn deflate_accepts_zlib_and_raw_streams() {
        use async_compression::tokio::bufread::{DeflateEncoder, ZlibEncoder};
        use tokio::io::AsyncReadExt;

        let data = b"deflated content ".repeat(100);
        let mut zlib = Vec::new();
        ZlibEncoder::new(&data[..]).read_to_end(&mut zlib).await.unwrap();
        let mut raw = Vec::new();
        DeflateEncoder::new(&data[..])
            .read_to_end(&mut raw)
            .await
            .unwrap();
        assert!(looks_like_zlib(&zlib));
        assert!(!looks_like_zlib(&raw));

        for encoded in [zlib, raw, Vec::new()] {
            let expect_empty = encoded.is_empty();
            let mut r = decode_layers(Box::pin(std::io::Cursor::new(encoded)), &[Encoding::Deflate]);
            let mut out = Vec::new();
            let res = r.read_to_end(&mut out).await;
            if expect_empty {
                // An empty body is not a valid zlib stream either way.
                assert!(res.is_err() || out.is_empty());
            } else {
                res.unwrap();
                assert_eq!(out, data);
            }
        }
    }
}

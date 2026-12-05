// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! Streaming response decoding (gzip, deflate, br, zstd) with a counter of
//! raw (compressed) bytes, used for progress and decompression-bomb checks.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_compression::tokio::bufread::{BrotliDecoder, GzipDecoder, ZlibDecoder, ZstdDecoder};
use futures_util::TryStreamExt;
use http::HeaderMap;
use http::header::CONTENT_ENCODING;
use http_body_util::BodyExt;
use hyper::body::Incoming;
use tokio::io::{AsyncRead, BufReader};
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
    let mut r: BodyReader = Box::pin(StreamReader::new(stream));
    for enc in encodings.iter().rev() {
        let buffered = BufReader::with_capacity(64 * 1024, r);
        r = match enc {
            Encoding::Gzip => {
                let mut d = GzipDecoder::new(buffered);
                d.multiple_members(true);
                Box::pin(d)
            }
            Encoding::Deflate => Box::pin(ZlibDecoder::new(buffered)),
            Encoding::Brotli => Box::pin(BrotliDecoder::new(buffered)),
            Encoding::Zstd => Box::pin(ZstdDecoder::new(buffered)),
        };
    }
    r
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
}

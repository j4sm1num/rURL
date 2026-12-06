// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

//! Reading the response body: decoding, limits, idle timeouts, and handing
//! chunks to a sink (stdout printer or download file).

pub mod decode;
pub mod download;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::AsyncReadExt;

use crate::error::{Error, Result, Stage, classify_body_error};
use crate::output::printer::Flow;
use decode::BodyReader;

const READ_BUFFER: usize = 64 * 1024;
/// The compression-ratio check starts after this many decoded bytes, so
/// small, highly compressible responses are never affected.
const RATIO_CHECK_AFTER: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    /// Maximum decoded body size (`--max-filesize` / `--max-decoded-size`).
    pub max_bytes: Option<u64>,
    /// Maximum decoded/raw ratio (`0` disables).
    pub max_ratio: u64,
    /// Idle timeout between reads.
    pub read_timeout: Option<Duration>,
}

/// Stream the body into `sink` until EOF or until the sink asks to stop.
/// Returns the number of decoded bytes delivered.
pub async fn pump<F>(mut reader: BodyReader, raw: &Arc<AtomicU64>, limits: Limits, mut sink: F) -> Result<u64>
where
    F: FnMut(&[u8]) -> Result<Flow>,
{
    let mut buf = vec![0u8; READ_BUFFER];
    let mut total: u64 = 0;
    loop {
        let read = reader.read(&mut buf);
        let n = match limits.read_timeout {
            Some(t) => tokio::time::timeout(t, read)
                .await
                .map_err(|_| Error::Timeout(Stage::Read))?,
            None => read.await,
        }
        .map_err(classify_body_error)?;
        if n == 0 {
            return Ok(total);
        }
        total = total.saturating_add(n as u64);

        if let Some(max) = limits.max_bytes
            && total > max
        {
            return Err(Error::LimitExceeded(format!(
                "response body exceeds the size limit of {max} bytes"
            )));
        }
        if limits.max_ratio > 0 && total > RATIO_CHECK_AFTER {
            let raw_bytes = raw.load(Ordering::Relaxed).max(1);
            if total / raw_bytes > limits.max_ratio {
                return Err(Error::LimitExceeded(format!(
                    "decompression ratio exceeds {}:1 ({total} bytes from {raw_bytes}); \
                     possible decompression bomb (adjust with --max-compression-ratio)",
                    limits.max_ratio
                )));
            }
        }

        let chunk = buf.get(..n).unwrap_or_default();
        if sink(chunk)? == Flow::Stop {
            return Ok(total);
        }
    }
}

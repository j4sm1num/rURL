// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

//! Safe downloads.
//!
//! * file names from the server are reduced to a harmless basename;
//! * existing files are never replaced silently;
//! * data goes to a temporary `.NAME.rurl-part` file next to the target and
//!   is moved into place atomically after `fsync`;
//! * the partial file is removed on failure or Ctrl-C (kept with `--continue`).

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use http::HeaderMap;
use http::header::{CONTENT_DISPOSITION, CONTENT_RANGE, CONTENT_TYPE, ETAG, LAST_MODIFIED};
use url::Url;

use crate::error::{Error, Result};

const MAX_NAME_BYTES: usize = 255;
const WRITE_BUFFER: usize = 256 * 1024;

// ---- file names --------------------------------------------------------------

/// Extract the file name from `Content-Disposition` (RFC 6266), preferring
/// the RFC 5987 `filename*` form.
pub fn filename_from_disposition(value: &str) -> Option<String> {
    let mut plain = None;
    let mut extended = None;
    for param in split_params(value).into_iter().skip(1) {
        let Some((key, val)) = param.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim();
        match key.as_str() {
            "filename*" => {
                // charset'lang'percent-encoded
                let mut parts = val.splitn(3, '\'');
                let charset = parts.next().unwrap_or("").to_ascii_lowercase();
                let _lang = parts.next();
                if let Some(encoded) = parts.next() {
                    let bytes: Vec<u8> = percent_encoding::percent_decode_str(encoded).collect();
                    let decoded = if charset == "utf-8" {
                        String::from_utf8(bytes).ok()
                    } else {
                        // ISO-8859-1: bytes map 1:1 to code points.
                        Some(bytes.iter().map(|&b| char::from(b)).collect())
                    };
                    extended = decoded.or(extended);
                }
            }
            "filename" => plain = Some(unquote(val)),
            _ => {}
        }
    }
    extended.or(plain).filter(|s| !s.is_empty())
}

/// Split on `;` outside of quoted strings.
fn split_params(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut escaped = false;
    for c in s.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' if quoted => {
                cur.push(c);
                escaped = true;
            }
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            ';' if !quoted => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

fn unquote(s: &str) -> String {
    match s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        Some(inner) => {
            let mut out = String::with_capacity(inner.len());
            let mut chars = inner.chars();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    if let Some(n) = chars.next() {
                        out.push(n);
                    }
                } else {
                    out.push(c);
                }
            }
            out
        }
        None => s.to_owned(),
    }
}

/// Last non-empty path segment of the URL, percent-decoded.
pub fn filename_from_url(url: &Url) -> Option<String> {
    let seg = url.path_segments()?.rev().find(|s| !s.is_empty())?;
    let decoded = percent_encoding::percent_decode_str(seg)
        .decode_utf8_lossy()
        .into_owned();
    (!decoded.is_empty()).then_some(decoded)
}

const WINDOWS_RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9",
    "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Reduce an untrusted name to a safe basename. Never returns a path with
/// separators, `.`/`..`, a leading dot, control characters, or an empty string.
pub fn sanitize_filename(name: &str) -> String {
    // Only the last component of either separator style.
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let replaced: String = base
        .chars()
        .map(|c| match c {
            c if c.is_control() => '_',
            '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => {
                '_'
            }
            c => c,
        })
        .collect();
    let mut s = replaced.trim_matches(|c: char| c == ' ' || c == '.').to_owned();
    let stem = s.split('.').next().unwrap_or("").to_ascii_lowercase();
    if WINDOWS_RESERVED.contains(&stem.as_str()) {
        s.insert(0, '_');
    }
    if s.len() > MAX_NAME_BYTES {
        s = truncate_keeping_extension(&s, MAX_NAME_BYTES);
    }
    if s.is_empty() { "download".to_owned() } else { s }
}

fn truncate_keeping_extension(s: &str, max: usize) -> String {
    let (stem, ext) = match s.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.len() <= 16 => (stem, Some(ext)),
        _ => (s, None),
    };
    let budget = max.saturating_sub(ext.map_or(0, |e| e.len() + 1));
    let mut cut = budget.min(stem.len());
    while !stem.is_char_boundary(cut) {
        cut -= 1;
    }
    let stem = stem.get(..cut).unwrap_or("");
    match ext {
        Some(e) => format!("{stem}.{e}"),
        None => stem.to_owned(),
    }
}

/// Pick the file name for `--download`.
pub fn choose_filename(headers: &HeaderMap, url: &Url) -> String {
    let from_header = headers
        .get(CONTENT_DISPOSITION)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .and_then(|v| filename_from_disposition(&v));
    if let Some(raw) = from_header.or_else(|| filename_from_url(url)) {
        return sanitize_filename(&raw);
    }
    // Nameless resource: derive an extension from the content type.
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|ct| ct.split(';').next())
        .and_then(|essence| mime_guess::get_mime_extensions_str(essence.trim()))
        // Prefer the conventional spelling where several exist (html over htm).
        .and_then(|exts| {
            ["html", "jpg", "txt", "json", "xml"]
                .iter()
                .find(|p| exts.contains(p))
                .or_else(|| exts.first())
        })
        .map_or_else(
            || "download".to_owned(),
            |ext| sanitize_filename(&format!("index.{ext}")),
        )
}

// ---- writing -----------------------------------------------------------------

/// The partial file for a target: `.NAME.rurl-part` in the same directory.
pub fn part_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    target.with_file_name(format!(".{name}.rurl-part"))
}

fn meta_path(part: &Path) -> PathBuf {
    let mut s = part.as_os_str().to_owned();
    s.push(".meta");
    PathBuf::from(s)
}

/// State needed to resume a download.
#[derive(Debug, Clone)]
pub struct ResumeState {
    pub offset: u64,
    /// Strong validator for `If-Range` (`ETag` or `Last-Modified`).
    pub validator: Option<String>,
}

pub fn resume_state(target: &Path) -> Option<ResumeState> {
    let part = part_path(target);
    let meta = fs::symlink_metadata(&part).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let validator = fs::read_to_string(meta_path(&part))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && s.is_ascii() && !s.chars().any(|c| c.is_ascii_control()));
    Some(ResumeState {
        offset: meta.len(),
        validator,
    })
}

/// A strong validator usable in `If-Range`, from the response headers.
pub fn validator(headers: &HeaderMap) -> Option<String> {
    if let Some(etag) = headers.get(ETAG).and_then(|v| v.to_str().ok())
        && !etag.starts_with("W/")
    {
        return Some(etag.to_owned());
    }
    headers
        .get(LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

/// Parse `Content-Range: bytes START-END/TOTAL` (or `bytes */TOTAL`).
/// Returns `(start, total)`.
pub fn parse_content_range(headers: &HeaderMap) -> Option<(Option<u64>, Option<u64>)> {
    let v = headers.get(CONTENT_RANGE)?.to_str().ok()?.trim();
    let rest = v.strip_prefix("bytes")?.trim_start();
    let (range, total) = rest.split_once('/')?;
    let total = total.trim().parse::<u64>().ok();
    let start = if range.trim() == "*" {
        None
    } else {
        Some(range.split_once('-')?.0.trim().parse::<u64>().ok()?)
    };
    Some((start, total))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamePolicy {
    /// `--output FILE`: exactly this name; fail if it exists.
    Exact,
    /// `--download`: add `-1`, `-2`, ... if the name is taken.
    Unique,
}

/// A download in progress. Dropping it without [`Download::commit`] removes
/// the partial file, unless it is kept for `--continue`.
#[derive(Debug)]
pub struct Download {
    target: PathBuf,
    part: PathBuf,
    file: Option<BufWriter<File>>,
    policy: NamePolicy,
    overwrite: bool,
    keep_partial: bool,
    committed: bool,
    pub written: u64,
}

impl Download {
    /// Start a download into `target`. With `append_from = Some(offset)`, the
    /// existing partial file is continued (it must have exactly `offset` bytes).
    pub fn start(
        target: PathBuf,
        policy: NamePolicy,
        overwrite: bool,
        keep_partial: bool,
        append_from: Option<u64>,
        validator: Option<&str>,
    ) -> Result<Self> {
        let part = part_path(&target);
        let file = match append_from {
            Some(offset) => {
                let f = OpenOptions::new()
                    .append(true)
                    .open(&part)
                    .map_err(|e| Error::io(format!("cannot open '{}'", part.display()), e))?;
                let len = f.metadata().map_or(0, |m| m.len());
                if len != offset {
                    return Err(Error::usage(format!(
                        "partial file '{}' changed during the request",
                        part.display()
                    )));
                }
                f
            }
            None => {
                if keep_partial {
                    // A fresh start for --continue replaces a stale part file.
                    remove_if_file(&part);
                }
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&part)
                    .map_err(|e| {
                        if e.kind() == io::ErrorKind::AlreadyExists {
                            Error::usage(format!(
                                "'{}' exists: another download may be running (or remove it)",
                                part.display()
                            ))
                        } else {
                            Error::io(format!("cannot create '{}'", part.display()), e)
                        }
                    })?
            }
        };
        if keep_partial {
            let meta = meta_path(&part);
            match validator {
                Some(v) => {
                    let _ = fs::write(&meta, v);
                }
                None if append_from.is_none() => remove_if_file(&meta),
                None => {}
            }
        }
        Ok(Download {
            target,
            part,
            file: Some(BufWriter::with_capacity(WRITE_BUFFER, file)),
            policy,
            overwrite,
            keep_partial,
            committed: false,
            written: 0,
        })
    }

    pub fn write_chunk(&mut self, chunk: &[u8]) -> Result<()> {
        let f = self
            .file
            .as_mut()
            .ok_or_else(|| Error::usage("download already finished"))?;
        f.write_all(chunk)
            .map_err(|e| Error::io(format!("cannot write '{}'", self.part.display()), e))?;
        self.written = self.written.saturating_add(chunk.len() as u64);
        Ok(())
    }

    /// Flush, fsync and move the file into place. Returns the final path.
    pub fn commit(mut self) -> Result<PathBuf> {
        if let Some(w) = self.file.take() {
            let f = w
                .into_inner()
                .map_err(|e| Error::io(format!("cannot write '{}'", self.part.display()), e.into_error()))?;
            f.sync_all()
                .map_err(|e| Error::io(format!("cannot sync '{}'", self.part.display()), e))?;
        }
        let final_path = self.place()?;
        self.committed = true;
        remove_if_file(&meta_path(&self.part));
        Ok(final_path)
    }

    fn place(&self) -> Result<PathBuf> {
        if self.overwrite {
            if fs::symlink_metadata(&self.target).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(Error::usage(format!(
                    "refusing to overwrite '{}': it is a symbolic link",
                    self.target.display()
                )));
            }
            fs::rename(&self.part, &self.target)
                .map_err(|e| Error::io(format!("cannot move file to '{}'", self.target.display()), e))?;
            return Ok(self.target.clone());
        }
        let mut n = 0u32;
        loop {
            let candidate = match n {
                0 => self.target.clone(),
                _ => numbered(&self.target, n),
            };
            match link_no_clobber(&self.part, &candidate) {
                Ok(()) => {
                    remove_if_file(&self.part);
                    return Ok(candidate);
                }
                Err(e)
                    if e.kind() == io::ErrorKind::AlreadyExists
                        && self.policy == NamePolicy::Unique
                        && n < 1000 =>
                {
                    n += 1;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(Error::usage(format!(
                        "'{}' already exists; use --overwrite to replace it",
                        candidate.display()
                    )));
                }
                Err(e) => return Err(Error::io(format!("cannot create '{}'", candidate.display()), e)),
            }
        }
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if let Some(mut w) = self.file.take() {
            let _ = w.flush();
        }
        if !self.keep_partial {
            remove_if_file(&self.part);
            remove_if_file(&meta_path(&self.part));
        }
    }
}

fn remove_if_file(p: &Path) {
    if fs::symlink_metadata(p).is_ok_and(|m| m.is_file()) {
        let _ = fs::remove_file(p);
    }
}

fn numbered(target: &Path, n: u32) -> PathBuf {
    let name = target
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let new = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem}-{n}.{ext}"),
        _ => format!("{name}-{n}"),
    };
    target.with_file_name(new)
}

/// Atomically create `to` with the content of `from`, failing if `to`
/// exists (hard link; falls back to a checked rename where links are not
/// supported).
fn link_no_clobber(from: &Path, to: &Path) -> io::Result<()> {
    match fs::hard_link(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        Err(_) => {
            if fs::symlink_metadata(to).is_ok() {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "file exists"));
            }
            fs::rename(from, to)
        }
    }
}

/// `--output` targets that are written to directly instead of through a
/// partial file and a rename: `-` (stdout) and anything that exists but is
/// neither a regular file nor a directory, such as `/dev/null` or a FIFO.
/// Renaming over those would replace the device node itself.
pub fn is_direct_target(path: &Path) -> bool {
    path.as_os_str() == "-" || fs::metadata(path).is_ok_and(|m| !m.is_file() && !m.is_dir())
}

/// Open a direct target for writing (see [`is_direct_target`]).
pub async fn open_direct(path: &Path) -> Result<Box<dyn Write + Send>> {
    if path.as_os_str() == "-" {
        return Ok(Box::new(io::stdout()));
    }
    // Opening a FIFO blocks until a reader appears: do it off the runtime.
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .await
        .map_err(|e| Error::io(format!("cannot open '{}'", path.display()), e))?;
    Ok(Box::new(file.into_std().await))
}

/// Fail early (before any network I/O) when `--output` would clobber a file.
pub fn check_output_target(path: &Path, overwrite: bool) -> Result<()> {
    if is_direct_target(path) {
        return Ok(());
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
        && !parent.is_dir()
    {
        return Err(Error::usage(format!(
            "directory '{}' does not exist",
            parent.display()
        )));
    }
    if path.is_dir() {
        return Err(Error::usage(format!("'{}' is a directory", path.display())));
    }
    if !overwrite && fs::symlink_metadata(path).is_ok() {
        return Err(Error::usage(format!(
            "'{}' already exists; use --overwrite to replace it",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    #[test]
    fn content_disposition() {
        assert_eq!(
            filename_from_disposition("attachment; filename=\"a b.txt\""),
            Some("a b.txt".into())
        );
        assert_eq!(
            filename_from_disposition("attachment; filename=plain.bin"),
            Some("plain.bin".into())
        );
        assert_eq!(
            filename_from_disposition(
                "attachment; filename=\"fallback.txt\"; filename*=UTF-8''%D1%84%D0%B0%D0%B9%D0%BB.txt"
            ),
            Some("файл.txt".into())
        );
        assert_eq!(
            filename_from_disposition("attachment; filename=\"semi;colon.txt\""),
            Some("semi;colon.txt".into())
        );
        assert_eq!(
            filename_from_disposition("attachment; filename*=iso-8859-1'en'caf%E9.txt"),
            Some("café.txt".into())
        );
        assert_eq!(filename_from_disposition("inline"), None);
    }

    #[test]
    fn sanitizes_hostile_names() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(
            sanitize_filename("..\\..\\windows\\system32\\evil.dll"),
            "evil.dll"
        );
        assert_eq!(sanitize_filename("/abs/path.txt"), "path.txt");
        assert_eq!(sanitize_filename(".bashrc"), "bashrc");
        assert_eq!(sanitize_filename(".."), "download");
        assert_eq!(sanitize_filename(""), "download");
        assert_eq!(sanitize_filename("a\x1b[31mb\nc.txt"), "a_[31mb_c.txt");
        assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_filename("evil\u{202e}txt.exe"), "evil_txt.exe");
        assert_eq!(sanitize_filename("what?.txt"), "what_.txt");
        let long = format!("{}.tar.gz", "a".repeat(300));
        let s = sanitize_filename(&long);
        assert!(s.len() <= 255 && std::path::Path::new(&s).extension().is_some_and(|e| e == "gz"));
        let long_utf8 = "я".repeat(200);
        assert!(sanitize_filename(&long_utf8).len() <= 255);
    }

    #[test]
    fn chooses_names() {
        let url = Url::parse("https://x.org/dl/report%20v2.pdf?x=1").unwrap();
        assert_eq!(choose_filename(&HeaderMap::new(), &url), "report v2.pdf");
        let mut h = HeaderMap::new();
        h.insert(
            CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment; filename=\"../../.ssh/authorized_keys\""),
        );
        assert_eq!(choose_filename(&h, &url), "authorized_keys");
        let root = Url::parse("https://x.org/").unwrap();
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
        assert_eq!(choose_filename(&h, &root), "index.html");
    }

    #[test]
    fn content_range() {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_RANGE, HeaderValue::from_static("bytes 100-199/1000"));
        assert_eq!(parse_content_range(&h), Some((Some(100), Some(1000))));
        h.insert(CONTENT_RANGE, HeaderValue::from_static("bytes */1000"));
        assert_eq!(parse_content_range(&h), Some((None, Some(1000))));
        h.insert(CONTENT_RANGE, HeaderValue::from_static("bytes 5-9/*"));
        assert_eq!(parse_content_range(&h), Some((Some(5), None)));
    }

    #[test]
    fn download_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("f.txt");
        std::fs::write(&target, "old").unwrap();

        // Unique policy picks a new name instead of clobbering.
        let mut d = Download::start(target.clone(), NamePolicy::Unique, false, false, None, None).unwrap();
        d.write_chunk(b"new").unwrap();
        let placed = d.commit().unwrap();
        assert_eq!(placed, dir.path().join("f-1.txt"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert!(!part_path(&target).exists());

        // Exact policy refuses.
        let mut d = Download::start(target.clone(), NamePolicy::Exact, false, false, None, None).unwrap();
        d.write_chunk(b"x").unwrap();
        assert!(d.commit().is_err());
        assert!(!part_path(&target).exists(), "failed commit cleans up");

        // Dropping without commit removes the partial file.
        let mut d =
            Download::start(dir.path().join("g"), NamePolicy::Exact, false, false, None, None).unwrap();
        d.write_chunk(b"partial").unwrap();
        drop(d);
        assert!(!part_path(&dir.path().join("g")).exists());

        // ...unless it is kept for --continue, and it can be resumed.
        let g = dir.path().join("g");
        let mut d =
            Download::start(g.clone(), NamePolicy::Exact, false, true, None, Some("\"etag1\"")).unwrap();
        d.write_chunk(b"hello ").unwrap();
        drop(d);
        let st = resume_state(&g).unwrap();
        assert_eq!(st.offset, 6);
        assert_eq!(st.validator.as_deref(), Some("\"etag1\""));
        let mut d = Download::start(g.clone(), NamePolicy::Exact, false, true, Some(6), None).unwrap();
        d.write_chunk(b"world").unwrap();
        d.commit().unwrap();
        assert_eq!(std::fs::read_to_string(&g).unwrap(), "hello world");
        assert!(resume_state(&g).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn overwrite_refuses_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        let mut d = Download::start(link.clone(), NamePolicy::Exact, true, false, None, None).unwrap();
        d.write_chunk(b"x").unwrap();
        assert!(d.commit().is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    }
}

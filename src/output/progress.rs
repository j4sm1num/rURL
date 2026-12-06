// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

//! A lightweight download progress line on stderr.

use std::io::Write;
use std::time::{Duration, Instant};

const REDRAW: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub struct Progress {
    start: Instant,
    last_draw: Option<Instant>,
    total: Option<u64>,
    initial: u64,
    done: u64,
    enabled: bool,
}

#[allow(clippy::cast_precision_loss)]
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit + 1 < UNITS.len() {
        v /= 1024.0;
        unit += 1;
    }
    let name = UNITS.get(unit).copied().unwrap_or("B");
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {name}")
    }
}

fn human_duration(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

impl Progress {
    /// `total` is the full size of the resource, `initial` what is already on disk.
    pub fn new(total: Option<u64>, initial: u64, enabled: bool) -> Self {
        Progress {
            start: Instant::now(),
            last_draw: None,
            total,
            initial,
            done: initial,
            enabled,
        }
    }

    pub fn advance(&mut self, n: u64) {
        self.done = self.done.saturating_add(n);
        if !self.enabled {
            return;
        }
        let now = Instant::now();
        if self.last_draw.is_some_and(|t| now.duration_since(t) < REDRAW) {
            return;
        }
        self.last_draw = Some(now);
        self.draw(now);
    }

    fn rate(&self, now: Instant) -> f64 {
        let secs = now.duration_since(self.start).as_secs_f64().max(1e-3);
        #[allow(clippy::cast_precision_loss)]
        let r = self.done.saturating_sub(self.initial) as f64 / secs;
        r
    }

    fn draw(&self, now: Instant) {
        let rate = self.rate(now);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let rate_s = format!("{}/s", human_bytes(rate as u64));
        let line = match self.total {
            Some(total) if total > 0 => {
                #[allow(clippy::cast_precision_loss)]
                let pct = (self.done as f64 / total as f64 * 100.0).min(100.0);
                let left = total.saturating_sub(self.done);
                #[allow(clippy::cast_precision_loss)]
                let eta = if rate > 0.0 {
                    human_duration(Duration::from_secs_f64((left as f64 / rate).min(1e7)))
                } else {
                    "--:--".to_owned()
                };
                format!(
                    "  {} / {}  {pct:5.1}%  {rate_s}  ETA {eta}",
                    human_bytes(self.done),
                    human_bytes(total)
                )
            }
            _ => format!("  {}  {rate_s}", human_bytes(self.done)),
        };
        let mut err = std::io::stderr().lock();
        let _ = write!(err, "\r\x1b[2K{line}");
        let _ = err.flush();
    }

    /// Clear the progress line.
    pub fn clear(&mut self) {
        if self.enabled && self.last_draw.is_some() {
            let mut err = std::io::stderr().lock();
            let _ = write!(err, "\r\x1b[2K");
            let _ = err.flush();
        }
    }

    pub fn summary(&self) -> String {
        let now = Instant::now();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let rate = self.rate(now) as u64;
        format!(
            "{} in {:.1}s ({}/s)",
            human_bytes(self.done.saturating_sub(self.initial)),
            now.duration_since(self.start).as_secs_f64(),
            human_bytes(rate)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1536), "1.5 KiB");
        assert_eq!(human_bytes(10 << 20), "10.0 MiB");
    }

    #[test]
    fn durations() {
        assert_eq!(human_duration(Duration::from_secs(75)), "1:15");
        assert_eq!(human_duration(Duration::from_secs(3725)), "1:02:05");
    }
}

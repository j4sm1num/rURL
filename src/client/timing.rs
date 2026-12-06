// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

//! Per-stage timings of a request.

use std::fmt::Write as _;
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct Timings {
    pub dns: Option<Duration>,
    pub connect: Option<Duration>,
    pub tls: Option<Duration>,
    /// From sending the request to receiving the response headers.
    pub ttfb: Option<Duration>,
    pub total: Option<Duration>,
    pub reused: bool,
}

fn ms(d: Option<Duration>) -> String {
    d.map_or_else(
        || "-".to_owned(),
        |d| format!("{:.1} ms", d.as_secs_f64() * 1000.0),
    )
}

impl Timings {
    pub fn report(&self) -> String {
        let mut s = String::new();
        if self.reused {
            s.push_str("  connection   reused\n");
        } else {
            let _ = writeln!(s, "  dns          {}", ms(self.dns));
            let _ = writeln!(s, "  connect      {}", ms(self.connect));
            if self.tls.is_some() {
                let _ = writeln!(s, "  tls          {}", ms(self.tls));
            }
        }
        let _ = writeln!(s, "  first byte   {}", ms(self.ttfb));
        let _ = write!(s, "  total        {}", ms(self.total));
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_format() {
        let t = Timings {
            dns: Some(Duration::from_millis(2)),
            connect: Some(Duration::from_millis(3)),
            tls: None,
            ttfb: Some(Duration::from_micros(4500)),
            total: Some(Duration::from_millis(10)),
            reused: false,
        };
        let r = t.report();
        assert!(r.contains("dns          2.0 ms"));
        assert!(!r.contains("tls"));
        assert!(r.contains("first byte   4.5 ms"));
    }
}

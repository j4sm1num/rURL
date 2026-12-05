// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! Everything that is written to the terminal or to stdout.

pub mod json;
pub mod printer;
pub mod progress;
pub mod sanitize;
pub mod theme;

use std::io::IsTerminal;

/// Colors are used only on a terminal, never when `NO_COLOR` is set
/// (<https://no-color.org>) or `TERM=dumb`.
pub fn colors_allowed(is_tty: bool) -> bool {
    is_tty
        && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
        && std::env::var_os("TERM").is_none_or(|t| t != "dumb")
}

pub fn stderr_colors() -> bool {
    colors_allowed(std::io::stderr().is_terminal())
}

fn stderr_line(label: &str, style: anstyle::Style, msg: &str) {
    let msg = sanitize::sanitize_str(msg);
    if stderr_colors() {
        eprintln!("{style}rurl: {label}:{style:#} {msg}");
    } else {
        eprintln!("rurl: {label}: {msg}");
    }
}

pub fn warn(msg: &str) {
    stderr_line("warning", theme::Theme::default().warning, msg);
}

pub fn error(msg: &str) {
    stderr_line("error", theme::Theme::default().error, msg);
}

/// Informational line for verbose output (`* ...`) on stderr.
pub fn note(msg: &str) {
    let msg = sanitize::sanitize_str(msg);
    if stderr_colors() {
        let dim = theme::Theme::default().dim;
        eprintln!("{dim}* {msg}{dim:#}");
    } else {
        eprintln!("* {msg}");
    }
}

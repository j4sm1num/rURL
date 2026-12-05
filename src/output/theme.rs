// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

//! Color palette (standard ANSI colors, so terminal themes apply).

use anstyle::{AnsiColor, Style};

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub method: Style,
    pub url: Style,
    pub version: Style,
    pub status_ok: Style,
    pub status_redirect: Style,
    pub status_error: Style,
    pub header_name: Style,
    pub json_key: Style,
    pub json_string: Style,
    pub json_number: Style,
    pub json_literal: Style,
    pub dim: Style,
    pub warning: Style,
    pub error: Style,
}

impl Default for Theme {
    fn default() -> Self {
        let fg = |c: AnsiColor| Style::new().fg_color(Some(c.into()));
        Theme {
            method: fg(AnsiColor::Green).bold(),
            url: fg(AnsiColor::Cyan),
            version: fg(AnsiColor::Blue),
            status_ok: fg(AnsiColor::Green).bold(),
            status_redirect: fg(AnsiColor::Yellow).bold(),
            status_error: fg(AnsiColor::Red).bold(),
            header_name: fg(AnsiColor::Cyan),
            json_key: fg(AnsiColor::Blue).bold(),
            json_string: fg(AnsiColor::Green),
            json_number: fg(AnsiColor::Magenta),
            json_literal: fg(AnsiColor::Yellow),
            dim: Style::new().dimmed(),
            warning: fg(AnsiColor::Yellow).bold(),
            error: fg(AnsiColor::Red).bold(),
        }
    }
}

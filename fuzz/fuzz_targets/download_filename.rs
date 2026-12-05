// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

#![no_main]

use libfuzzer_sys::fuzz_target;
use rurl::response::download::{filename_from_disposition, sanitize_filename};

fn assert_safe(name: &str) {
    assert!(!name.is_empty());
    assert!(name.len() <= 255, "too long: {}", name.len());
    assert!(!name.contains('/') && !name.contains('\\'), "separator in {name:?}");
    assert!(!name.starts_with('.'), "hidden or relative: {name:?}");
    assert!(name != "." && name != "..");
    assert!(!name.chars().any(char::is_control), "control char in {name:?}");
}

fuzz_target!(|data: &str| {
    assert_safe(&sanitize_filename(data));
    if let Some(name) = filename_from_disposition(data) {
        assert_safe(&sanitize_filename(&name));
    }
});

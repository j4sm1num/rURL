// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

#![no_main]

use libfuzzer_sys::fuzz_target;
use rurl::cli::items::{Item, parse_item};

fuzz_target!(|data: &str| {
    if let Ok(Some(item)) = parse_item(data) {
        // Names of header and file items are never empty.
        match item {
            Item::Header { name, .. } | Item::HeaderRemove { name } | Item::HeaderEmpty { name } => {
                assert!(!name.is_empty());
            }
            Item::File { field, path, .. } => {
                assert!(!field.is_empty());
                assert!(!path.as_os_str().is_empty());
            }
            _ => {}
        }
    }
});

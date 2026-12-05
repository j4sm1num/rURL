// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rurl authors

#![no_main]

use libfuzzer_sys::fuzz_target;
use rurl::request::netrc::parse_lookup;

fuzz_target!(|data: &str| {
    let _ = parse_lookup(data, "example.com");
    let _ = parse_lookup(data, "");
});

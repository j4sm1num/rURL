// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

#![no_main]

use libfuzzer_sys::fuzz_target;
use rurl::output::json::format;

fuzz_target!(|data: &str| {
    if let Some(pretty) = format(data, 4, None, false) {
        // Formatting is idempotent and never changes the token stream.
        let again = format(&pretty, 4, None, false).expect("formatted output must stay valid JSON");
        assert_eq!(pretty, again);
        let strip = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        // Strings may contain spaces, so compare only when there are none.
        if !data.contains(' ') && !data.contains('\t') {
            assert_eq!(strip(data.trim_start_matches('\u{feff}')), strip(&pretty));
        }
    }
    // The sanitizing variant must never panic either.
    let _ = format(data, 2, None, true);
});

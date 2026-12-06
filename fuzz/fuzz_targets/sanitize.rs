// SPDX-License-Identifier: GPL-3.0-only
// Copyright (C) 2026 The rURL authors

#![no_main]

use libfuzzer_sys::fuzz_target;
use rurl::output::sanitize::{StreamSanitizer, sanitize_bytes};

fuzz_target!(|data: &[u8]| {
    let whole = sanitize_bytes(data);

    // No dangerous characters survive: only \n, \t and CR as part of CRLF.
    let mut chars = whole.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' | '\t' => {}
            '\r' => assert_eq!(chars.peek(), Some(&'\n'), "lone CR in {whole:?}"),
            c => {
                assert!(!c.is_control(), "control char {c:?} in {whole:?}");
                assert!(!matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'));
            }
        }
    }

    // Streaming in two chunks gives the same result as one call.
    if let Some(&first) = data.first() {
        let split = usize::from(first) % (data.len() + 1);
        let (a, b) = data.split_at(split);
        let mut s = StreamSanitizer::default();
        let mut streamed = s.push(a);
        streamed.push_str(&s.push(b));
        streamed.push_str(&s.finish());
        assert_eq!(streamed, whole);
    }
});

// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::libk::cmdline::*;

const CLOCK: &[u8] = b"afn.hal.zarch.clock";

fn looks_up_exact_namespaced_key_and_keeps_loader_options_separate() {
    let line = CommandLine::new(
        b"syssize=64M clock=legacy\t afn.hal.zarch.clock.extra=foo\r\nafn.hal.zarch.clock=host-tod",
    );
    assert_eq!(line.value(CLOCK), Ok(Some(&b"host-tod"[..])));
    assert_eq!(line.value(b"afn.hal.clock"), Ok(None));
    assert_eq!(line.value(b"AFN.hal.zarch.clock"), Ok(None));
    assert_eq!(CommandLine::new(b"").value(CLOCK), Ok(None));
}

fn borrows_raw_values_after_the_first_equals() {
    let line = CommandLine::new(b"afn.hal.zarch.clock=\xff='raw'");
    assert_eq!(line.value(CLOCK), Ok(Some(&b"\xff='raw'"[..])));
}

fn reports_missing_and_duplicate_values() {
    for line in [&b"afn.hal.zarch.clock"[..], b"afn.hal.zarch.clock="] {
        assert_eq!(
            CommandLine::new(line).value(CLOCK),
            Err(LookupError::MissingValue)
        );
    }
    let line = CommandLine::new(b"afn.hal.zarch.clock=host-tod afn.hal.zarch.clock=host-tod");
    assert_eq!(line.value(CLOCK), Err(LookupError::DuplicateKey));
}

pub fn run() {
    looks_up_exact_namespaced_key_and_keeps_loader_options_separate();
    borrows_raw_values_after_the_first_equals();
    reports_missing_and_duplicate_values();
}

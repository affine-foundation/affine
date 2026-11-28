// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::*;

fn renders_fixed_columns_and_calendar_boundaries() {
    for (seconds, nanos, expected) in [
        (START_2000 - 1, 999_999_999, "----- 23:59:59.99"),
        (START_2000, 999_999_999, "00001 00:00:00.99"),
        (START_2000 + 365 * SECONDS_PER_DAY, 0, "00366 00:00:00.00"),
        (START_2000 + 366 * SECONDS_PER_DAY, 0, "01001 00:00:00.00"),
        (START_2100 - 1, 0, "99365 23:59:59.00"),
        (START_2100, 0, "----- 00:00:00.00"),
    ] {
        let mut line = [0; 17];
        let mut writer = crate::sys::logging::LineWriter {
            line: &mut line,
            len: 0,
        };
        write_utc(&mut writer, seconds, nanos).unwrap();
        assert_eq!(writer.len, expected.len());
        assert_eq!(&line, expected.as_bytes());
    }
}

pub fn run() {
    renders_fixed_columns_and_calendar_boundaries();
}

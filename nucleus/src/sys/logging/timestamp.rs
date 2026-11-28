// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use core::fmt::{self, Write};

const SECONDS_PER_DAY: i64 = 86_400;
const START_2000: i64 = 946_684_800;
const START_2100: i64 = 4_102_444_800;
const DAYS_PER_CYCLE: i64 = 1_461;

pub(super) fn write_utc(writer: &mut impl Write, seconds: i64, nanoseconds: u32) -> fmt::Result {
    if (START_2000..START_2100).contains(&seconds) {
        let days = (seconds - START_2000) / SECONDS_PER_DAY;
        let first_year = days / DAYS_PER_CYCLE * 4;
        let day_in_cycle = days % DAYS_PER_CYCLE;
        // Every four-year cycle in the YYDDD window starts with a leap year.
        let (year, day) = if day_in_cycle < 366 {
            (first_year, day_in_cycle + 1)
        } else {
            let after_leap = day_in_cycle - 366;
            (first_year + 1 + after_leap / 365, after_leap % 365 + 1)
        };
        write!(writer, "{year:02}{day:03}")?;
    } else {
        writer.write_str("-----")?;
    }

    let time = seconds.rem_euclid(SECONDS_PER_DAY);
    let hour = time / 3_600;
    let minute = time % 3_600 / 60;
    let second = time % 60;
    let centisecond = nanoseconds / 10_000_000;
    write!(
        writer,
        " {hour:02}:{minute:02}:{second:02}.{centisecond:02}"
    )
}

#[cfg(feature = "ipl-tests")]
#[path = "../../../tests/ipl/timestamp.rs"]
pub mod ipl_tests;

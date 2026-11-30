// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

mod timestamp;
#[cfg(feature = "ipl-tests")]
pub use timestamp::ipl_tests;

use super::state;
use crate::{
    drivers::console,
    hal::zarch::cpu::{clock, percpu},
    libk::cmdline::{CMDLINE_LOG_TRACE, CommandLine},
};
use affine_abi::crash::{self, CrashRecord};
use affine_messages::{Diagnostic, Record};
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicU8, Ordering};

macro_rules! log {
    ($id:ident, $($arg:expr),+ $(,)?) => {
        $crate::sys::logging::emit(&::affine_messages::ids::$id($($arg),+))
    };
    ($what:expr $(,)?) => {{
        #[allow(unused_imports)]
        use ::affine_messages::ids::*;
        $crate::sys::logging::emit(&$what)
    }};
}

macro_rules! trace {
    ($subsystem:ident, $($arg:tt)+) => {
        if $crate::sys::logging::trace_enabled($crate::sys::logging::TraceSubsystem::$subsystem) {
            $crate::sys::logging::emit_trace(core::format_args!($($arg)+));
        }
    };
}

pub(crate) use {log, trace};

const HEADER_LEN: usize = 37;
const TRACE_TEXT_LEN: usize = 120;
const TRACE_NO_ID: &str = "-T-R-A-C-E-";

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum WallClockSource {
    Stp = 1,
    HostTod = 2,
}

static WALL_CLOCK_SOURCE: AtomicU8 = AtomicU8::new(0);
static TRACE_SUBSYSTEMS: AtomicU8 = AtomicU8::new(0);

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum TraceSubsystem {
    Hal = 1 << 0,
    Memory = 1 << 1,
    System = 1 << 2,
}

pub(crate) fn configure_trace(command_line: &CommandLine<'_>) {
    let mask = match command_line.value(CMDLINE_LOG_TRACE) {
        Ok(None | Some(b"off")) => Some(0),
        Ok(Some(b"all")) => Some(
            TraceSubsystem::Hal as u8 | TraceSubsystem::Memory as u8 | TraceSubsystem::System as u8,
        ),
        Ok(Some(value)) => value.split(|&byte| byte == b',').try_fold(0, |mask, name| {
            let subsystem = match name {
                b"HL" => TraceSubsystem::Hal,
                b"MM" => TraceSubsystem::Memory,
                b"SY" => TraceSubsystem::System,
                _ => return None,
            };
            Some(mask | subsystem as u8)
        }),
        Err(_) => None,
    };
    TRACE_SUBSYSTEMS.store(mask.unwrap_or(0), Ordering::Relaxed);
    if mask.is_none() {
        log!(AFNSYLG001W);
    }
}

pub(crate) fn set_wall_clock_source(source: WallClockSource) {
    WALL_CLOCK_SOURCE.store(source as u8, Ordering::Release);
}

pub(crate) fn emit<D: Diagnostic + ?Sized>(diagnostic: &D) {
    let current = state::current();
    if !matches!(current, state::State::Quiesce) {
        emit_record(diagnostic.record(), current);
    }
}

/// The terminal owner calls this after it has confirmed peer stop.
pub(super) fn emit_terminal(record: Record) {
    emit_record(record, state::State::Quiesce);
}

fn emit_record(record: Record, current: state::State) {
    const LINE_LEN: usize = HEADER_LEN + affine_messages::MAX_TEXT_LEN;
    const { assert!(LINE_LEN <= console::MAX_RECORD_LEN) };
    let mut line = [0; LINE_LEN];
    write_line(
        &mut line,
        current as u8 as char,
        record.id(),
        format_args!("{record}"),
    );
}

#[inline]
pub(crate) fn trace_enabled(subsystem: TraceSubsystem) -> bool {
    TRACE_SUBSYSTEMS.load(Ordering::Relaxed) & subsystem as u8 != 0
        && !matches!(state::current(), state::State::Quiesce)
}

pub(crate) fn emit_trace(text: fmt::Arguments<'_>) {
    const LINE_LEN: usize = HEADER_LEN + TRACE_TEXT_LEN;
    const { assert!(LINE_LEN <= console::MAX_RECORD_LEN) };
    let mut line = [0; LINE_LEN];
    write_line(&mut line, '-', TRACE_NO_ID, text);
}

fn write_line(line: &mut [u8], state: char, id: &str, text: fmt::Arguments<'_>) {
    let mut writer = LineWriter { line, len: 0 };
    let cpu = percpu::current();
    let _ = write!(writer, "{state} ");
    let time = cpu.and_then(|cpu| {
        if matches!(super::state::current(), super::state::State::Quiesce) {
            return None;
        }
        match WALL_CLOCK_SOURCE.load(Ordering::Acquire) {
            source if source == WallClockSource::Stp as u8 => {
                clock::TimingFacilities::detect(&cpu.facilities)
                    .utc_now()
                    .ok()
            }
            source if source == WallClockSource::HostTod as u8 => {
                clock::host_utc_now(&cpu.facilities).ok()
            }
            _ => None,
        }
    });
    if let Some(time) = time {
        let _ = timestamp::write_utc(&mut writer, time.seconds, time.nanoseconds);
    } else {
        let _ = writer.write_str("----- --:--:--.--");
    }
    let _ = writer.write_str(" C");
    match cpu {
        Some(cpu) if cpu.logical_id.get() <= 0xfff => {
            let _ = write!(writer, "{:03X}", cpu.logical_id.get());
        }
        _ => {
            let _ = writer.write_str("---");
        }
    }
    let _ = write!(writer, " {id} ");
    let _ = writer.write_fmt(text);
    let len = writer.len;
    if state == super::state::State::Quiesce as u8 as char {
        console::write_emergency_ascii(&line[..len]);
    } else {
        console::write_ascii(&line[..len]);
    }
}

pub(super) fn crash_record(
    trace: &CrashRecord,
    fatal: Record,
    stop_failure: Option<Record>,
    diagnostic: Option<Record>,
) -> [u8; crash::SIZE] {
    let mut bytes = trace.encode();
    let mut writer = LineWriter {
        line: &mut bytes[crash::TEXT_OFFSET..],
        len: 0,
    };
    // Preserve the fatal evidence even if the original record needs the
    // rest of the buffer.
    let mut truncated = write!(writer, "{} {}", fatal.id(), fatal).is_err();
    if let Some(record) = stop_failure {
        truncated |= write!(writer, " | {} {}", record.id(), record).is_err();
    }
    if let Some(record) = diagnostic {
        truncated |= write!(writer, " | {} {}", record.id(), record).is_err();
    }
    if truncated {
        bytes[crash::FLAGS_OFFSET] |= crash::Flags::TRUNCATED_TEXT.bits();
    }
    bytes
}

struct LineWriter<'a> {
    line: &'a mut [u8],
    len: usize,
}

impl Write for LineWriter<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let available = &mut self.line[self.len..];
        let count = text.len().min(available.len());

        for (dest, byte) in available[..count].iter_mut().zip(text.bytes()) {
            *dest = if byte.is_ascii_graphic() || byte == b' ' {
                byte
            } else {
                b'?'
            };
        }

        self.len += count;
        if count < text.len() {
            Err(fmt::Error)
        } else {
            Ok(())
        }
    }
}

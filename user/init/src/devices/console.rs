// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{receive, submit};
use crate::syscall;
use affine_abi::{
    device::{CONSOLE_WRITE_MAX, CSS_CONSOLE_WRITE, CSS_SENSE_ID},
    object::{Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{DEVICE_BIND, DEVICE_FENCE, OBJ_CLOSE, OBJ_CREATE, PORT_RECV, TIME_NOW},
};
use core::fmt::{self, Write};

const NULL: Handle = Handle::from_raw(0);
const CONSOLE_BADGE: u64 = 9;

pub(super) fn now() -> Result<u64, StatusCode> {
    syscall::call(TIME_NOW, NULL, [0; 4]).map(|[now, ..]| now)
}

pub(super) fn wait_without_completion(port: Handle, duration_ns: u64) -> Result<(), StatusCode> {
    if syscall::call(PORT_RECV, port, [0, 0, 0, now()? + duration_ns]) == Err(StatusCode::TIMED_OUT)
    {
        Ok(())
    } else {
        Err(StatusCode::INTERNAL_FAILURE)
    }
}

pub(super) struct Console {
    device: Handle,
    port: Handle,
}

impl Console {
    pub(super) fn open(device: Handle, funding: Handle, slot: u64) -> Result<Self, StatusCode> {
        let [raw, ..] = syscall::call(
            OBJ_CREATE,
            funding,
            [
                ObjectType::Port as u64,
                slot,
                u64::from(Rights::READ.bits()),
                0,
            ],
        )?;
        let port = Handle::from_raw(raw);
        syscall::call(DEVICE_BIND, device, [raw, CONSOLE_BADGE, 0, 0])?;
        let ticket = submit(device, CSS_SENSE_ID, 0, 0)?;
        receive(port, device, ticket, CONSOLE_BADGE)??;
        Ok(Self { device, port })
    }

    pub(super) fn write(&self, text: fmt::Arguments<'_>) -> Result<(), StatusCode> {
        let mut record = Record {
            bytes: [0; CONSOLE_WRITE_MAX],
            len: 0,
        };
        record
            .write_fmt(text)
            .map_err(|_| StatusCode::INTERNAL_FAILURE)?;
        let ticket = submit(
            self.device,
            CSS_CONSOLE_WRITE,
            record.bytes.as_ptr() as u64,
            record.len as u64,
        )?;
        if receive(self.port, self.device, ticket, CONSOLE_BADGE)?? != [record.len as u64, 0, 0] {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        Ok(())
    }

    pub(super) fn pause(&self, duration_ns: u64) -> Result<(), StatusCode> {
        wait_without_completion(self.port, duration_ns)
    }

    pub(super) fn close(self) -> Result<(), StatusCode> {
        syscall::call(DEVICE_FENCE, self.device, [0; 4])?;
        syscall::call(OBJ_CLOSE, self.port, [0; 4]).map(|_| ())
    }
}

struct Record {
    bytes: [u8; CONSOLE_WRITE_MAX],
    len: usize,
}

impl Write for Record {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.len + text.len();
        let output = self.bytes.get_mut(self.len..end).ok_or(fmt::Error)?;
        for (byte, ascii) in output.iter_mut().zip(text.bytes()) {
            *byte = match ascii {
                b'A'..=b'I' => 0xC1 + (ascii - b'A'),
                b'J'..=b'R' => 0xD1 + (ascii - b'J'),
                b'S'..=b'Z' => 0xE2 + (ascii - b'S'),
                b'0'..=b'9' => 0xF0 + (ascii - b'0'),
                b' ' => 0x40,
                b'.' => 0x4B,
                _ => return Err(fmt::Error),
            };
        }
        self.len = end;
        Ok(())
    }
}

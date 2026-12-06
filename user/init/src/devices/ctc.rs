// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{console, receive, submit};
use crate::{create_port, syscall};
use affine_abi::{
    device::{
        CSS_CTC_MAX, CSS_CTC_READ, CSS_CTC_SET_EXTENDED, CSS_CTC_WRITE, CSS_SENSE_ID,
        CSS_STATUS_ATTENTION, DEVICE_COMPLETE,
    },
    object::Handle,
    status::StatusCode,
    syscall::{
        DEVICE_BIND, DEVICE_EVENTS, DEVICE_FENCE, DEVICE_LISTEN, DEVICE_RESET, OBJ_CLOSE,
        POOL_USAGE, THREAD_YIELD, TRANSFER_QUERY,
    },
};
use affine_zx::css;

const BADGE: u64 = 0x3088;
const TIMEOUT_NS: u64 = 8_000_000_000;
const UNMATCHED_READ_NS: u64 = 100_000_000;
const FIRST: &[u8] = b"Affine CTC record";
const SECOND: &[u8; 21] = b"Affine CTC peer reply";

pub(super) fn check(
    [left, right]: [Handle; 2],
    console: Handle,
    funding: Handle,
    first_vacant: u32,
    other_io: impl FnOnce() -> Result<(), StatusCode>,
) -> Result<(), StatusCode> {
    let usage = || syscall::call(POOL_USAGE, funding, [0; 4]);
    let baseline = usage()?;
    let mut vacant = first_vacant;
    let left = Endpoint::open(left, funding, &mut vacant)?;
    let right = Endpoint::open(right, funding, &mut vacant)?;
    set_extended_pair(&left, &right)?;

    if submit(left.device, CSS_CTC_READ, 1, 16) != Err(StatusCode::INVALID_ARGUMENT)
        || submit(left.device, CSS_CTC_READ, 0, CSS_CTC_MAX as u64 + 1)
            != Err(StatusCode::INVALID_ARGUMENT)
        || submit(left.device, CSS_CTC_SET_EXTENDED, 0, 1) != Err(StatusCode::INVALID_ARGUMENT)
        || submit(left.device, CSS_CTC_WRITE, u64::MAX, 1) != Err(StatusCode::FAULT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    // Leave the channel command pending while independent endpoints run.
    let pending = left.read(64, TIMEOUT_NS)?;
    if syscall::call(TRANSFER_QUERY, left.device, [pending, 0, 0, 0])
        != Err(StatusCode::WOULD_BLOCK)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    other_io()?;
    if syscall::call(TRANSFER_QUERY, left.device, [pending, 0, 0, 0])
        != Err(StatusCode::WOULD_BLOCK)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let sent = right.write(FIRST)?;
    left.check_read(pending, FIRST)?;
    right.check_write(sent, FIRST.len())?;

    right.events()?;
    let mut payload = *SECOND;
    let sent = left.write(&payload)?;
    payload.fill(0xA5);
    core::hint::black_box(&payload);
    right.wait_attention()?;
    let received = right.read(64, TIMEOUT_NS)?;
    right.check_read(received, SECOND)?;
    left.check_write(sent, SECOND.len())?;

    // An unmatched read can time out while the peer still owns the
    // command. Feed it late data, then recover via the ordinary fence.
    let stale = left.read(64, UNMATCHED_READ_NS)?;
    left.wait_completion()?;
    let mut bytes = [0xA5; 64];
    if css::ctc_collect(left.device, stale, &mut bytes) != Err(StatusCode::UNKNOWN_OUTCOME)
        || bytes != [0xA5; 64]
        || syscall::call(DEVICE_FENCE, left.device, [0; 4]) != Err(StatusCode::NOT_QUIESCENT)
        || syscall::call(DEVICE_RESET, left.device, [0; 4]) != Err(StatusCode::NOT_QUIESCENT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let sent = right.write(FIRST)?;
    right.check_write(sent, FIRST.len())?;
    let deadline = wait_until()?;
    loop {
        match syscall::call(DEVICE_RESET, left.device, [0; 4]) {
            Ok(_) => break,
            Err(StatusCode::NOT_QUIESCENT) if console::now()? < deadline => {
                syscall::call(THREAD_YIELD, crate::NULL, [0; 4])?;
            }
            Err(status) => return Err(status),
        }
    }
    if css::ctc_collect(left.device, stale, &mut bytes) != Err(StatusCode::INVALID_HANDLE) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(OBJ_CLOSE, left.port, [0; 4])?;
    let mut vacant = first_vacant;
    let left = Endpoint::open(left.device, funding, &mut vacant)?;
    set_extended_pair(&left, &right)?;
    let received = left.read(CSS_CTC_MAX, TIMEOUT_NS)?;
    let record: [u8; CSS_CTC_MAX] = core::array::from_fn(|i| (i % 251) as u8);
    let sent = right.write(&record)?;
    left.check_read(received, &record)?;
    right.check_write(sent, record.len())?;
    left.close()?;
    right.close()?;
    let reporter = console::Console::open(console, funding, u64::from(first_vacant))?;
    reporter.write(format_args!("ROOT TASK CTC COEXISTENCE VERIFIED"))?;
    reporter.close()?;
    if usage()? != baseline {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(())
}

fn wait_until() -> Result<u64, StatusCode> {
    Ok(console::now()?.saturating_add(TIMEOUT_NS))
}

// BUSY from submission means SSCH never accepted the request. While a
// listener is idle, peer attention can arrive just before SSCH.
fn submit_when_idle<T>(mut submit: impl FnMut() -> Result<T, StatusCode>) -> Result<T, StatusCode> {
    let deadline = wait_until()?;
    loop {
        match submit() {
            Err(StatusCode::BUSY) if console::now()? < deadline => {
                syscall::call(THREAD_YIELD, crate::NULL, [0; 4])?;
            }
            result => return result,
        }
    }
}

fn set_extended_pair(left: &Endpoint, right: &Endpoint) -> Result<(), StatusCode> {
    // FCTC can report intervention required until the peer has announced
    // readiness. Only retry this control command.
    match left.set_extended() {
        Ok(()) | Err(StatusCode::DEVICE_ERROR) => {}
        Err(status) => return Err(status),
    }
    right.set_extended()?;
    left.set_extended()
}

struct Endpoint {
    device: Handle,
    port: Handle,
}

impl Endpoint {
    fn open(device: Handle, funding: Handle, vacant: &mut u32) -> Result<Self, StatusCode> {
        let port = create_port(funding, vacant)?;
        syscall::call(DEVICE_BIND, device, [port.raw(), BADGE, 0, 0])?;
        let ticket = submit_when_idle(|| submit(device, CSS_SENSE_ID, 0, 0))?;
        let [length, first, _] = receive(port, device, ticket, BADGE)??;
        if length < 7 || first.to_be_bytes()[1..4] != [0x30, 0x88, 0x1E] {
            return Err(StatusCode::DEVICE_ERROR);
        }
        submit_when_idle(|| syscall::call(DEVICE_LISTEN, device, [0; 4]))?;
        Ok(Self { device, port })
    }

    fn events(&self) -> Result<u64, StatusCode> {
        syscall::call(DEVICE_EVENTS, self.device, [0; 4]).map(|[status, ..]| status)
    }

    fn wait_attention(&self) -> Result<(), StatusCode> {
        let deadline = wait_until()?;
        while self.events()? & CSS_STATUS_ATTENTION == 0 {
            css::wait_signal(self.port, BADGE, deadline)?;
        }
        Ok(())
    }

    fn wait_completion(&self) -> Result<(), StatusCode> {
        let deadline = wait_until()?;
        while css::wait_signal(self.port, BADGE, deadline)? & DEVICE_COMPLETE == 0 {}
        Ok(())
    }

    fn read(&self, capacity: usize, timeout_ns: u64) -> Result<u64, StatusCode> {
        submit_when_idle(|| css::ctc_read(self.device, capacity, timeout_ns))
    }

    fn write(&self, bytes: &[u8]) -> Result<u64, StatusCode> {
        submit_when_idle(|| css::ctc_write(self.device, bytes, TIMEOUT_NS))
    }

    fn check_read(&self, ticket: u64, expected: &[u8]) -> Result<(), StatusCode> {
        self.wait_completion()?;
        if css::ctc_collect(self.device, ticket, &mut [0; 1]) != Err(StatusCode::BUFFER_TOO_SMALL)
            || syscall::call(
                TRANSFER_QUERY,
                self.device,
                [ticket, u64::MAX, expected.len() as u64, 0],
            ) != Err(StatusCode::FAULT)
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        let mut buffer = [0xA5; CSS_CTC_MAX];
        let length = css::ctc_collect(self.device, ticket, &mut buffer)?;
        if length != expected.len()
            || &buffer[..length] != expected
            || buffer[length..].iter().any(|byte| *byte != 0xA5)
            || css::ctc_collect(self.device, ticket, &mut buffer) != Err(StatusCode::INVALID_HANDLE)
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        Ok(())
    }

    fn set_extended(&self) -> Result<(), StatusCode> {
        let ticket = submit_when_idle(|| css::ctc_set_extended(self.device, TIMEOUT_NS))?;
        self.wait_completion()?;
        syscall::call(TRANSFER_QUERY, self.device, [ticket, 0, 0, 0]).map(|_| ())
    }

    fn check_write(&self, ticket: u64, length: usize) -> Result<(), StatusCode> {
        self.wait_completion()?;
        if syscall::call(TRANSFER_QUERY, self.device, [ticket, 0, 0, 0])? != [length as u64, 0, 0] {
            return Err(StatusCode::DEVICE_ERROR);
        }
        Ok(())
    }

    fn close(self) -> Result<(), StatusCode> {
        syscall::call(DEVICE_FENCE, self.device, [0; 4])?;
        syscall::call(OBJ_CLOSE, self.port, [0; 4]).map(|_| ())
    }
}

// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! Raw z/Architecture Service-Call Logical Processor access and the
//! Hercules/LPAR line-mode console transport.

use super::{
    clock::{TimingFacilities, TodTicks, timer::TimerInterrupt},
    ctlreg::Cr0,
    fixup,
    inventory::CPUS,
    irq, translate,
};
use crate::{libk::charconv, mm::boot::PAGE_SIZE, sync::KernelContext};
use core::{
    arch::asm,
    cell::UnsafeCell,
    sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering},
};

const SCCB_BYTES: usize = PAGE_SIZE as usize;
const HEADER_BYTES: usize = 8;
const IMMEDIATE: u8 = 0x80;
const RESPONSE_COMPLETE: u16 = 0x0020;
const RESPONSE_INVALID_MASK_LENGTH: u16 = 0x74f0;
const EVENT_MSG: u8 = 0x02;
const EVENT_PMSGCMD: u8 = 0x09;
const EVENT_MASKS_OFFSET: usize = 12;
const REQUEST_TIMEOUT: TodTicks = TodTicks::from_ns_ceil(100_000_000).unwrap();
const BUSY_RETRY_INTERVAL: TodTicks = TodTicks::from_ns_ceil(1_000_000).unwrap();

pub const READ_SCP_INFO: u32 = 0x0002_0001;
pub const READ_EVENT_DATA: u32 = 0x0077_0005;
pub const WRITE_EVENT_DATA: u32 = 0x0076_0005;
pub const WRITE_EVENT_MASK: u32 = 0x0078_0005;

#[repr(C, align(4096))]
struct SccbPage(UnsafeCell<[u8; SCCB_BYTES]>);

// Only a Transaction can access the page, and it cannot borrow the page
// while the matching firmware completion is outstanding.
unsafe impl Sync for SccbPage {}

static SCCB: SccbPage = SccbPage(UnsafeCell::new([0; SCCB_BYTES]));
static IN_USE: AtomicBool = AtomicBool::new(false);
static PENDING: AtomicU32 = AtomicU32::new(0);
static CONSOLE_EVENT: AtomicU8 = AtomicU8::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InUse,
    FirmwareBusy,
    NotOperational,
    InvalidSccb,
    Timeout,
    Response(u16),
}

struct Transaction {
    address: u32,
}

impl Transaction {
    fn begin() -> Result<Self, Error> {
        IN_USE
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map_err(|_| Error::InUse)?;
        let mut transaction = Self { address: 0 };
        if PENDING.load(Ordering::Acquire) != 0 {
            return Err(Error::InUse);
        }
        let address = translate::real_address(SCCB.0.get().cast())
            .filter(|address| address.is_multiple_of(PAGE_SIZE))
            .filter(|address| (8192..0x8000_0000).contains(address))
            .ok_or(Error::InvalidSccb)?;
        transaction.address = address as u32;
        Ok(transaction)
    }

    fn prepare(&mut self, length: usize) -> &mut [u8; SCCB_BYTES] {
        // The successful acquisition excluded other callers and confirmed
        // that firmware relinquished the page.
        let bytes = unsafe { &mut *SCCB.0.get() };
        bytes[..length].fill(0);
        put_u16(bytes, 0, length as u16);
        bytes
    }

    fn submit(&mut self, command: u32) -> Result<(), Error> {
        // Publish the address before SERVC, since another CPU can handle
        // the completion before the issuing CPU has observed its CC.
        PENDING.store(self.address, Ordering::Release);
        match service_instruction(command, self.address) {
            0 => return Ok(()),
            cc => {
                PENDING.store(0, Ordering::Release);
                match cc {
                    1 => Ok(()),
                    2 => Err(Error::FirmwareBusy),
                    _ => Err(Error::NotOperational),
                }
            }
        }
    }

    fn completed(&self) -> Option<&[u8; SCCB_BYTES]> {
        if PENDING.load(Ordering::Acquire) != 0 {
            return None;
        }
        // SERVC completed synchronously or the service signal returned
        // ownership of the page. IN_USE excludes another submitter.
        Some(unsafe { &*SCCB.0.get() })
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        // On timeout the pending address still pins the static page until
        // the original service signal arrives.
        IN_USE.store(false, Ordering::Release);
    }
}

fn service_instruction(command: u32, address: u32) -> u32 {
    let condition: u32;
    // The transaction owns the SCCB and supplies a low real address.
    // An unavailable SERVC instruction takes the installed fixup.
    unsafe {
        asm!(
            "lhi {condition},3",
            ".insn rre,0xb2200000,{command},{sccb}",
            "2: ipm {condition}",
            "srl {condition},28",
            "nill {condition},3",
            "3:",
            fixup::entry!("2b", "3b", "{operation}"),
            command = in(reg) command,
            sccb = in(reg) u64::from(address),
            condition = out(reg) condition,
            operation = const fixup::OPERATION_EXCEPTION,
            options(nostack),
        );
    }
    condition
}

fn get_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([bytes[offset], bytes[offset + 1]])
}

fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
}

/// Execute a one-page firmware request on the BSP after service signals are
/// enabled. The caller must be in IPL or supervisor thread context with a free
/// CPU timer. The transport copies back the SCCB and returns its response word.
///
/// # Safety
///
/// The command and SCCB must form a valid firmware request. Any memory named
/// by the command must remain reserved for firmware through completion,
/// including after this function reports a timeout.
pub unsafe fn raw_call(
    context: &mut KernelContext<'_>,
    command: u32,
    sccb: &mut [u8],
) -> Result<u16, Error> {
    if context.cpu().logical_id != CPUS.bsp_id() {
        return Err(Error::NotOperational);
    }
    if !(HEADER_BYTES..=SCCB_BYTES).contains(&sccb.len())
        || usize::from(get_u16(sccb, 0)) != sccb.len()
    {
        return Err(Error::InvalidSccb);
    }
    let mut transaction = Transaction::begin()?;
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let now = || {
        timing
            .read_tod()
            .map(|sample| sample.value)
            .map_err(|_| Error::NotOperational)
    };
    let start = now()?;
    irq::with_disabled(|| {
        let bytes = transaction.prepare(sccb.len());
        bytes[..sccb.len()].copy_from_slice(sccb);
        put_u16(bytes, 6, 0);
        loop {
            match transaction.submit(command) {
                Ok(()) => break,
                Err(Error::FirmwareBusy) => {
                    let elapsed = now()?.since(start).ok_or(Error::NotOperational)?;
                    let remaining = REQUEST_TIMEOUT.0.saturating_sub(elapsed.0);
                    if remaining == 0 {
                        return Err(Error::FirmwareBusy);
                    }
                    let interval = TodTicks(remaining.min(BUSY_RETRY_INTERVAL.0));
                    TimerInterrupt::wait(context, interval).map_err(|_| Error::InUse)?;
                }
                Err(error) => return Err(error),
            }
        }

        loop {
            if let Some(bytes) = transaction.completed() {
                sccb.copy_from_slice(&bytes[..sccb.len()]);
                return Ok(get_u16(sccb, 6));
            }
            let elapsed = now()?.since(start).ok_or(Error::NotOperational)?;
            let remaining = REQUEST_TIMEOUT.0.saturating_sub(elapsed.0);
            if remaining == 0 {
                return Err(Error::Timeout);
            }
            TimerInterrupt::wait(context, TodTicks(remaining)).map_err(|_| Error::InUse)?;
        }
    })
}

pub fn initialize(context: &mut KernelContext<'_>) -> Result<bool, Error> {
    if context.cpu().logical_id != CPUS.bsp_id() {
        return Err(Error::NotOperational);
    }
    // Service signals have a single recipient, which also runs raw requests.
    irq::with_disabled(|| unsafe {
        Cr0::read().with_svc_signal_ssm(true).write();
    });

    // Request output events. Input remains disabled until an event consumer
    // is registered.
    let mut sccb = [0; EVENT_MASKS_OFFSET + 4 * 8];
    for mask_len in [8, 4] {
        let length = EVENT_MASKS_OFFSET + 4 * mask_len;
        let bytes = &mut sccb[..length];
        bytes.fill(0);
        put_u16(bytes, 0, length as u16);
        put_u16(bytes, 10, mask_len as u16);
        bytes[EVENT_MASKS_OFFSET + mask_len] = 0x40;
        bytes[EVENT_MASKS_OFFSET + mask_len + 1] = 0x80;
        match unsafe { raw_call(context, WRITE_EVENT_MASK, bytes) }? {
            RESPONSE_COMPLETE => {
                let receive = EVENT_MASKS_OFFSET + 2 * mask_len;
                let event = if bytes[receive] & 0x40 != 0 {
                    EVENT_MSG
                } else if bytes[receive + 1] & 0x80 != 0 {
                    EVENT_PMSGCMD
                } else {
                    return Ok(false);
                };
                CONSOLE_EVENT.store(event, Ordering::Release);
                return Ok(true);
            }
            RESPONSE_INVALID_MASK_LENGTH if mask_len == 8 => {}
            code => return Err(Error::Response(code)),
        }
    }
    Err(Error::Response(RESPONSE_INVALID_MASK_LENGTH))
}

/// Submit one line. An accepted asynchronous request retains the transport
/// page and completes through the service-signal handler.
pub fn write_ascii(ascii: &[u8]) -> bool {
    let event = CONSOLE_EVENT.load(Ordering::Acquire);
    if event == 0 || ascii.is_empty() {
        return false;
    }
    let Ok(mut transaction) = Transaction::begin() else {
        return false;
    };
    const EVENT_HEADER_BYTES: usize = 6;
    const MDB_HEADER_BYTES: usize = 12;
    const GENERAL_OBJECT_BYTES: usize = 56;
    const TEXT_OBJECT_BYTES: usize = 10;
    const MDB: usize = HEADER_BYTES + EVENT_HEADER_BYTES;
    const GENERAL_OBJECT: usize = MDB + MDB_HEADER_BYTES;
    const TEXT_OBJECT: usize = GENERAL_OBJECT + GENERAL_OBJECT_BYTES;
    const TEXT: usize = TEXT_OBJECT + TEXT_OBJECT_BYTES;
    let text = &ascii[..ascii.len().min(256)];
    let length = TEXT + text.len();
    let bytes = transaction.prepare(length);
    bytes[2] = IMMEDIATE;
    put_u16(bytes, HEADER_BYTES, (length - HEADER_BYTES) as u16);
    bytes[HEADER_BYTES + 2] = event;
    put_u16(bytes, MDB, (length - MDB) as u16);
    put_u16(bytes, MDB + 2, 1);
    bytes[MDB + 4..MDB + 8].copy_from_slice(&0xd4c4_c240_u32.to_be_bytes());
    bytes[MDB + 8..MDB + 12].copy_from_slice(&1_u32.to_be_bytes());
    put_u16(bytes, GENERAL_OBJECT, GENERAL_OBJECT_BYTES as u16);
    put_u16(bytes, GENERAL_OBJECT + 2, 1);
    put_u16(bytes, TEXT_OBJECT, (length - TEXT_OBJECT) as u16);
    put_u16(bytes, TEXT_OBJECT + 2, 4);
    put_u16(bytes, TEXT_OBJECT + 4, 0x1000);
    charconv::ascii_to_ebcdic_copy(text, &mut bytes[TEXT..length]);
    transaction.submit(WRITE_EVENT_DATA).is_ok()
        && transaction
            .completed()
            .is_none_or(|bytes| get_u16(bytes, 6) == RESPONSE_COMPLETE)
}

pub(crate) const SERVICE_SIGNAL_CODE: u16 = 0x2401;

pub(crate) fn handle_service_signal(parameter: u32) {
    let address = parameter & !7;
    if address != 0 {
        let _ = PENDING.compare_exchange(address, 0, Ordering::AcqRel, Ordering::Relaxed);
    }
}

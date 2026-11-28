// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::syscall;
use affine_abi::{
    ipc::{CapabilityTransfer, LentWindow as LentDescriptor},
    object::{Handle, Rights},
    status::StatusCode,
    syscall::{WINDOW_BIND, WINDOW_INFO, WINDOW_INFO_ACCESS, WINDOW_UNBIND},
};
use core::{arch::asm, marker::PhantomData};

const MVCOS_MAX_BYTES: usize = 4096;
// MVCOS operand-access controls use the PoP MSB numbering. The valid bit is
// the low bit of each half and the address-space-control occupies two bits.
const DESTINATION_PRIMARY: u64 = 0x0001_0000;
const SOURCE_PRIMARY: u64 = 0x0000_0001;
const DESTINATION_ACCESS_REGISTER: u64 = 0x0041_0000;
const SOURCE_ACCESS_REGISTER: u64 = 0x0000_0041;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowError {
    Status(StatusCode),
    OutOfRange,
    ReadOnly,
    Unbound,
}

impl From<StatusCode> for WindowError {
    fn from(status: StatusCode) -> Self {
        Self::Status(status)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowInfo {
    pub incarnation: u64,
    pub offset: u64,
    pub length: u64,
    pub alet: u32,
}

pub struct Window {
    slot: u64,
    alet: u32,
    length: u64,
    writable: bool,
    bound: bool,
    owns_slot: bool,
    thread: PhantomData<*mut ()>,
}

impl Window {
    pub fn bind(
        region: Handle,
        slot: u64,
        offset: u64,
        length: u64,
        writable: bool,
    ) -> Result<Self, WindowError> {
        let rights = Rights::READ
            | Rights::WINDOW
            | if writable {
                Rights::WRITE
            } else {
                Rights::empty()
            };
        let [alet, ..] = syscall::call(
            WINDOW_BIND,
            region,
            [slot, offset, length, u64::from(rights.bits())],
        )?;
        let alet =
            u32::try_from(alet).map_err(|_| WindowError::Status(StatusCode::INTERNAL_FAILURE))?;
        Ok(Self {
            slot,
            alet,
            length,
            writable,
            bound: true,
            owns_slot: true,
            thread: PhantomData,
        })
    }

    pub const fn len(&self) -> u64 {
        self.length
    }

    pub const fn is_empty(&self) -> bool {
        self.length == 0
    }

    pub fn info(&self) -> Result<WindowInfo, WindowError> {
        self.ensure_bound()?;
        let [incarnation, offset, length, _] =
            syscall::call_registers(WINDOW_INFO, self.slot, [0; 4])?;
        Ok(WindowInfo {
            incarnation,
            offset,
            length,
            alet: self.alet,
        })
    }

    pub fn read(&self, offset: u64, destination: &mut [u8]) -> Result<(), WindowError> {
        self.check_range(offset, destination.len())?;
        let mut completed = 0;
        while completed < destination.len() {
            let length = (destination.len() - completed).min(MVCOS_MAX_BYTES);
            let window_offset = offset + completed as u64;
            let destination = unsafe { destination.as_mut_ptr().add(completed) };
            unsafe { copy_from_window(self.alet, window_offset, destination, length) };
            completed += length;
        }
        Ok(())
    }

    pub fn write(&self, offset: u64, source: &[u8]) -> Result<(), WindowError> {
        self.ensure_bound()?;
        if !self.writable {
            return Err(WindowError::ReadOnly);
        }
        self.check_range(offset, source.len())?;
        let mut completed = 0;
        while completed < source.len() {
            let length = (source.len() - completed).min(MVCOS_MAX_BYTES);
            let window_offset = offset + completed as u64;
            let source = unsafe { source.as_ptr().add(completed) };
            unsafe { copy_to_window(self.alet, window_offset, source, length) };
            completed += length;
        }
        Ok(())
    }

    pub fn unbind(&mut self) -> Result<(), WindowError> {
        self.ensure_bound()?;
        syscall::call_registers(WINDOW_UNBIND, self.slot, [0; 4])?;
        self.bound = false;
        Ok(())
    }

    fn ensure_bound(&self) -> Result<(), WindowError> {
        if self.bound {
            Ok(())
        } else {
            Err(WindowError::Unbound)
        }
    }

    fn check_range(&self, offset: u64, length: usize) -> Result<(), WindowError> {
        self.ensure_bound()?;
        let end = offset
            .checked_add(u64::try_from(length).map_err(|_| WindowError::OutOfRange)?)
            .ok_or(WindowError::OutOfRange)?;
        if end > self.length {
            return Err(WindowError::OutOfRange);
        }
        Ok(())
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if self.bound && self.owns_slot {
            let _ = syscall::call_registers(WINDOW_UNBIND, self.slot, [0; 4]);
            self.bound = false;
        }
    }
}

/// Access to a Region lent to this Thread for one Port call.
pub struct LentWindow<'reply> {
    window: Window,
    reply: PhantomData<&'reply crate::ipc::ReplyToken>,
}

impl<'reply> LentWindow<'reply> {
    pub(crate) fn from_received(
        _: &'reply crate::ipc::ReplyToken,
        transfer: CapabilityTransfer,
    ) -> Result<Self, WindowError> {
        let LentDescriptor { slot, alet } =
            LentDescriptor::from_received(transfer).ok_or(StatusCode::INVALID_ARGUMENT)?;
        let slot = u64::from(slot);
        // The transfer may come from arbitrary user bytes. Confirm the
        // ALET and bounds against this Thread's live ART slot.
        let [live_alet, length, rights, _] =
            syscall::call_registers(WINDOW_INFO, slot, [WINDOW_INFO_ACCESS, 0, 0, 0])?;
        if live_alet != u64::from(alet)
            || length != transfer.region_length
            || rights != u64::from(transfer.rights.bits())
        {
            return Err(StatusCode::INVALID_ARGUMENT.into());
        }
        Ok(Self {
            window: Window {
                slot,
                alet,
                length,
                writable: transfer.rights.contains(Rights::WRITE),
                bound: true,
                owns_slot: false,
                thread: PhantomData,
            },
            reply: PhantomData,
        })
    }

    pub const fn slot(&self) -> u64 {
        self.window.slot
    }

    pub fn read(&self, offset: u64, destination: &mut [u8]) -> Result<(), WindowError> {
        self.window.read(offset, destination)
    }

    pub fn write(&self, offset: u64, source: &[u8]) -> Result<(), WindowError> {
        self.window.write(offset, source)
    }
}

unsafe fn copy_from_window(alet: u32, offset: u64, destination: *mut u8, length: usize) {
    let length = length as u64;
    unsafe {
        asm!(
            ".machine push",
            ".machine z13",
            "sar %a5,%r1",
            "llilf %r0,{controls}",
            "mvcos 0(%r4),0(%r5),%r6",
            ".machine pop",
            in("r1") u64::from(alet),
            in("r4") destination,
            in("r5") offset,
            in("r6") length,
            out("r0") _,
            controls = const DESTINATION_PRIMARY | SOURCE_ACCESS_REGISTER,
            options(nostack),
        );
    }
}

unsafe fn copy_to_window(alet: u32, offset: u64, source: *const u8, length: usize) {
    let length = length as u64;
    unsafe {
        asm!(
            ".machine push",
            ".machine z13",
            "sar %a5,%r1",
            "llilf %r0,{controls}",
            "mvcos 0(%r5),0(%r4),%r6",
            ".machine pop",
            in("r1") u64::from(alet),
            in("r4") source,
            in("r5") offset,
            in("r6") length,
            out("r0") _,
            controls = const DESTINATION_ACCESS_REGISTER | SOURCE_PRIMARY,
            options(nostack),
        );
    }
}

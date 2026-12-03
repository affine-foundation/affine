// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{io::IoInterruption, wait::channel_report_return};
use crate::sys::panic::{terminate, terminate_with};
use crate::{
    hal::zarch::cpu::{
        crash,
        inventory::CPUS,
        irq, lowcore,
        psw::{PswMask, ZPsw},
    },
    sync::KernelContext,
};
use affine_messages::ids;
use core::{
    ptr,
    sync::atomic::{AtomicBool, Ordering},
};

const CHANNEL_REPORT: u64 = 1 << (63 - 9);
// PoP chapter 11. A checkpoint has no live floating-point or vector data.
const PSW_VALID: u64 = 0xF << 40;
const GPRS_AND_CRS_VALID: u64 = 3 << 34;
const STORAGE_VALID: u64 = 1 << 32;
const ARS_VALID: u64 = 1 << 30;
const FPC_VALID: u64 = 1 << 20;
const TIMERS_VALID: u64 = 3 << 16;
const REQUIRED: u64 = CHANNEL_REPORT
    | PSW_VALID
    | GPRS_AND_CRS_VALID
    | STORAGE_VALID
    | ARS_VALID
    | FPC_VALID
    | TIMERS_VALID;
// Vector, FP, guarded storage, BEAR, TOD programmable register,
// and ancillary-report fields are permitted but are unused by the checkpoint.
const OPTIONAL: u64 = (1 << 38) | (1 << 36) | (3 << 26) | (1 << 21) | (1 << 19);

// The BSP's machine-check handler sets this flag. Its CSS engine clears it.
static CHANNEL_REPORT_PENDING: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn channel_report_probe(psws: &[ZPsw; 2]);
    fn channel_report_probe_return();
    fn channel_report_probe_done();
}

pub(crate) fn channel_report_enabled(context: &KernelContext<'_>) -> bool {
    context.cpu().logical_id == CPUS.bsp_id() && !channel_report_pending()
}

pub(crate) fn channel_report_pending() -> bool {
    CHANNEL_REPORT_PENDING.load(Ordering::Relaxed)
}

pub(crate) fn channel_reports_drained() {
    CHANNEL_REPORT_PENDING.store(false, Ordering::Relaxed);
}

const PROBE_MASK: PswMask = PswMask::KERNEL_DAT.with_machine_check_mask(true);

pub(crate) fn probe_channel_report(context: &KernelContext<'_>) {
    if channel_report_enabled(context) {
        let psws = [
            ZPsw {
                mask: PROBE_MASK,
                address: channel_report_probe_return as *const () as u64,
            },
            ZPsw {
                mask: PswMask::KERNEL_DAT,
                address: channel_report_probe_done as *const () as u64,
            },
        ];
        // The checkpoint runs in home space with no live FP/vector state.
        // Restore the caller's external and I/O mask after returning.
        irq::with_disabled(|| unsafe { channel_report_probe(&psws) });
    }
}

pub(super) fn terminate_unhandled_io(interruption: IoInterruption) -> ! {
    let _ = interruption;
    terminate(Some(ids::AFNHLCP055E))
}

pub(super) extern "C" fn machine_check() {
    let lc = lowcore::current();
    let code = unsafe { ptr::addr_of!((*lc).mcck_interruption_code).read_volatile() };
    if code & !OPTIONAL == REQUIRED {
        let psw = unsafe { (&raw const (*lc).mcck_old_psw).read_volatile() };
        let target = if psw.mask == PROBE_MASK
            && psw.address == channel_report_probe_return as *const () as u64
        {
            Some(ZPsw {
                mask: PswMask::KERNEL_DAT,
                address: channel_report_probe_done as *const () as u64,
            })
        } else {
            channel_report_return(psw)
        };
        if let Some(target) = target {
            CHANNEL_REPORT_PENDING.store(true, Ordering::Relaxed);
            unsafe { (&raw mut (*lc).return_mcck_psw).write_volatile(target) };
            return;
        }
    }
    let disposition = crash::machine_check_disposition(code);
    terminate_with(
        Some(ids::AFNHLCP066C(disposition as u8, code)),
        crash::machine_check(code),
    );
}

pub(super) extern "C" fn unexpected_restart() -> ! {
    terminate(Some(ids::AFNHLCP057E))
}

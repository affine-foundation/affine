// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    interrupt::InterruptFrame,
    lowcore,
    psw::PswMask,
    types::{IPL_STACK_SIZE, MCCK_STACK_SIZE, SF_RETADDR, STACK_FRAME_SIZE, STACK_SIZE},
};
use affine_uf::crash::{Cause, CrashRecord, Flags, MachineCheckDisposition};
use core::{arch::asm, ops::Range, ptr};

unsafe extern "C" {
    #[link_name = "asm!__hal_ipl_stack_top"]
    static IPL_STACK_TOP: u8;
    #[link_name = "ld!__affine_vma_start"]
    static TEXT_START: u8;
    #[link_name = "ld!__text_end"]
    static TEXT_END: u8;
}

pub(super) fn program(frame: &InterruptFrame, interruption: u32) -> CrashRecord {
    let mut report = CrashRecord::new(Cause::Program);
    report.flags = Flags::PSW_MASK | Flags::PSW_ADDRESS | Flags::GPRS;
    report.psw_mask = frame.psw.mask.into_bits();
    report.psw_address = frame.psw.address;
    report.r14 = frame.gprs[14];
    report.r15 = frame.gprs[15];
    report.interruption = u64::from(interruption);
    report
}

pub(super) fn machine_check(mcic: u64) -> CrashRecord {
    // PoP Chapter 11. System damage makes the saved context and its
    // validity bits meaningless.
    const SYSTEM_DAMAGE: u64 = 1 << 63;
    const PSW_ADDRESS: u64 = 1 << (63 - 23);
    const PSW_MASK: u64 = (1 << (63 - 20)) | (1 << (63 - 21)) | (1 << (63 - 22)) | PSW_ADDRESS;
    const GENERAL_REGISTERS: u64 = 1 << (63 - 28);

    let mut report = CrashRecord::new(Cause::MachineCheck);
    report.interruption = mcic;
    if mcic & SYSTEM_DAMAGE != 0 {
        return report;
    }
    let lc = lowcore::current();
    if mcic & PSW_MASK == PSW_MASK {
        report.psw_mask =
            unsafe { (&raw const (*lc).mcck_old_psw.mask).read_volatile() }.into_bits();
        report.flags |= Flags::PSW_MASK;
    }
    if mcic & PSW_ADDRESS != 0 {
        report.psw_address = unsafe { (&raw const (*lc).mcck_old_psw.address).read_volatile() };
        report.flags |= Flags::PSW_ADDRESS;
    }
    if mcic & GENERAL_REGISTERS != 0 {
        let gprs = unsafe { (&raw const (*lc).gpregs_save_area).cast::<u64>() };
        report.r14 = unsafe { gprs.add(14).read_volatile() };
        report.r15 = unsafe { gprs.add(15).read_volatile() };
        report.flags |= Flags::GPRS;
    }
    report
}

pub(super) fn machine_check_disposition(mcic: u64) -> MachineCheckDisposition {
    MachineCheckDisposition::from_mcic(mcic)
}

pub(crate) fn capture_trace(report: &mut CrashRecord) {
    if matches!(report.cause, Cause::MachineCheck) {
        return;
    }
    if matches!(report.cause, Cause::Program)
        && !PswMask::from_bits(report.psw_mask).problem_state()
        && let Some(stack) = stack_containing(report.r15)
    {
        report.flags |= Flags::INTERRUPTED_TRACE;
        walk(report, report.r15, stack);
    } else {
        let sp;
        unsafe {
            asm!("lgr {sp},%r15", sp = out(reg) sp, options(nomem, nostack, preserves_flags));
        }
        if let Some(stack) = stack_containing(sp) {
            walk(report, sp, stack);
        }
    }
}

fn stack_containing(sp: u64) -> Option<Range<u64>> {
    let lc = lowcore::current();
    let normal = unsafe { (&raw const (*lc).kernel_stack).read_volatile() };
    let irq = unsafe { (&raw const (*lc).async_stack).read_volatile() };
    let emergency = unsafe { (&raw const (*lc).mcck_stack).read_volatile() };
    let normal = if normal == 0 {
        ((&raw const IPL_STACK_TOP).addr() as u64, IPL_STACK_SIZE)
    } else {
        (normal, STACK_SIZE)
    };
    [normal, (irq, STACK_SIZE), (emergency, MCCK_STACK_SIZE)]
        .into_iter()
        .filter_map(|(top, len)| Some(top.checked_sub(len as u64)?..top))
        .find(|stack| contains_frame(stack, sp))
}

fn contains_frame(stack: &Range<u64>, sp: u64) -> bool {
    sp.is_multiple_of(8) && sp >= stack.start && sp <= stack.end - STACK_FRAME_SIZE as u64
}

fn walk(report: &mut CrashRecord, mut sp: u64, stack: Range<u64>) {
    let text = (&raw const TEXT_START).addr() as u64..(&raw const TEXT_END).addr() as u64;
    report.trace_stack = sp;
    for frame in &mut report.frames {
        let caller = unsafe { ptr::with_exposed_provenance::<u64>(sp as usize).read_volatile() };
        if caller == 0 {
            return;
        }
        if caller <= sp || !contains_frame(&stack, caller) {
            break;
        }
        let ra = unsafe {
            ptr::with_exposed_provenance::<u64>(caller as usize + SF_RETADDR).read_volatile()
        };
        if ra == 0 {
            return;
        }
        if !ra.is_multiple_of(2) || !text.contains(&ra) {
            break;
        }
        *frame = ra;
        report.depth += 1;
        sp = caller;
    }
    report.flags |= Flags::INCOMPLETE_TRACE;
}

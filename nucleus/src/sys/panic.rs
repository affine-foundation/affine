// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{logging, state};
use crate::hal::zarch::cpu::{
    crash, crash_record_saved, inventory::CPUS, irq, psw, save_crash_record,
};
use affine_abi::crash::{Cause, CrashRecord, DISABLED_WAIT, PEER_STOP_FAILED};
use affine_messages::{Record, ids};
use core::panic::PanicInfo;

#[panic_handler]
fn panic(_info: &PanicInfo<'_>) -> ! {
    #[cfg(feature = "ipl-tests")]
    if let Some(diagnostic) = crate::ipl_tests::failure(_info) {
        terminate(Some(diagnostic));
    }
    terminate(None)
}

pub(crate) fn terminate(diagnostic: Option<Record>) -> ! {
    terminate_with(diagnostic, CrashRecord::new(Cause::KernelFatal));
}

pub(crate) fn terminate_with(diagnostic: Option<Record>, mut report: CrashRecord) -> ! {
    irq::disable();
    if state::begin_quiesce() {
        let fatal = ids::AFNSYFE001X;
        save_crash_record(logging::crash_record(&report, fatal, None, diagnostic));
        crash::capture_trace(&mut report);
        if report.trace_stack != 0 {
            save_crash_record(logging::crash_record(&report, fatal, None, diagnostic));
        }
        if let Some(address) = CPUS.stop_other_cpus() {
            let record = ids::AFNSYFE002E(address.get());
            save_crash_record(logging::crash_record(
                &report,
                fatal,
                Some(record),
                diagnostic,
            ));
            psw::disabled_wait_at(PEER_STOP_FAILED + 2 * u64::from(address.get()));
        }
        if let Some(diagnostic) = diagnostic {
            logging::emit_terminal(diagnostic);
        }
        logging::emit_terminal(fatal);
        psw::disabled_wait_at(DISABLED_WAIT);
    }
    if crash_record_saved() {
        psw::disabled_wait_at(DISABLED_WAIT);
    }
    psw::disabled_wait();
}

// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

mod art;
pub(crate) mod budget_timing;
mod cmdline;
mod cpacf;
mod cspace;
mod dat;
mod frames;
mod ipc_benchmark;
mod memory;
mod pool;
mod qspinlock;
mod scheduler;

pub use qspinlock::before_qspinlock_link;

use crate::{
    hal::zarch::{
        cpu::{clock, interrupt, inventory::CPUS},
        css,
    },
    mm::{boot, dat::Dat, frames::FrameAllocator, region::RootRegions},
    sync::KernelContext,
    sys::logging::{self, log},
};
use affine_messages::{Record, ids};
use core::{
    panic::PanicInfo,
    sync::atomic::{AtomicU8, Ordering},
};

#[repr(u8)]
enum Suite {
    BootMemory = 1,
    CommandLine,
    Tod,
    Timestamp,
    Frames,
    QSpinLock,
    Interrupt,
    Dat,
    UserSyscall,
    Pool,
    CSpace,
    Scheduler,
    Memory,
    Css,
    Cpacf,
    ProgramCall,
    Art,
    Retirement,
    Restart,
}

static ACTIVE_SUITE: AtomicU8 = AtomicU8::new(0);

fn run_suite(suite: Suite, test: impl FnOnce()) {
    let suite = suite as u8;
    ACTIVE_SUITE.store(suite, Ordering::Relaxed);
    log!(AFNSYTS001I, suite);
    test();
}

pub fn run(
    context: &mut KernelContext<'_>,
    frames: &FrameAllocator<'_>,
    dat: &Dat,
    roots: &mut RootRegions<'_>,
    staged_root: bool,
) {
    run_suite(Suite::Interrupt, machine_check_classification);
    run_suite(Suite::BootMemory, boot::ipl_tests::run);
    run_suite(Suite::CommandLine, cmdline::run);
    run_suite(Suite::Tod, || {
        let timing = clock::TimingFacilities::detect(&context.cpu().facilities);
        assert!(timing.read_tod().unwrap().is_set);
        clock::ipl_tests::run();
    });
    run_suite(Suite::Timestamp, logging::ipl_tests::run);
    run_suite(Suite::Cpacf, || cpacf::run(context));
    run_suite(Suite::Memory, memory::run);
    run_suite(Suite::Frames, || frames::run(context, frames, roots));
    run_suite(Suite::Pool, || pool::run(context, frames, dat));
    run_suite(Suite::CSpace, || {
        cspace::run(context, frames);
        crate::sys::objects::ipl_cspace::run(context, frames, dat);
    });
    run_suite(Suite::QSpinLock, || qspinlock::run(context, frames, dat));
    run_suite(Suite::Interrupt, || interrupt::ipl_tests::run(context));
    run_suite(Suite::Css, || {
        crate::sys::device::check_transfer_owner();
        css::ipl_test(context, &frames.root_pool());
    });
    run_suite(Suite::Dat, || {
        dat::run(context, frames, dat);
        roots.with_test_page(|region| (dat::check_shared_region(context, frames, dat, region), ()));
    });
    run_suite(Suite::Art, || art::run(context, frames, dat, roots));
    run_suite(Suite::UserSyscall, || {
        // This fixture tears down every Space and Region grant before return.
        unsafe {
            roots.with_test_extent(|extent| {
                interrupt::ipl_user::run(context, frames, dat, extent, staged_root)
            })
        };
    });
    run_suite(Suite::Scheduler, || {
        scheduler::run(context, frames, dat, roots)
    });
    run_suite(Suite::Retirement, || {
        scheduler::run_retirement(context, frames, dat, roots)
    });
    run_suite(Suite::Restart, || {
        roots.with_test_page(|region| {
            let region = crate::sys::task::ipl_tests::run(context, frames, dat, region);
            (region, ())
        });
        scheduler::run_restart(context, frames, dat, roots);
    });
    run_suite(Suite::ProgramCall, || {
        ipc_benchmark::run(context, frames, dat)
    });
}

pub fn finish() {
    ACTIVE_SUITE.store(0, Ordering::Relaxed);
    log!(AFNSYTS002I, CPUS.count() as u16);
}

pub fn machine_check_classification() {
    use affine_uf::crash::MachineCheckDisposition;
    assert_eq!(
        MachineCheckDisposition::from_mcic(1 << 54),
        MachineCheckDisposition::ChannelReport
    );
    assert_eq!(
        MachineCheckDisposition::from_mcic(1 << 55),
        MachineCheckDisposition::Warning
    );
    assert_eq!(
        MachineCheckDisposition::from_mcic(1 << 58),
        MachineCheckDisposition::ExternalDamage
    );
    assert_eq!(
        MachineCheckDisposition::from_mcic(1 << 61),
        MachineCheckDisposition::Recovery
    );
    assert_eq!(
        MachineCheckDisposition::from_mcic(1 << 63),
        MachineCheckDisposition::Terminal
    );
}

pub fn secondary(context: &mut KernelContext<'_>) {
    pool::secondary(context);
    qspinlock::secondary(context);
    interrupt::ipl_user::secondary(context);
    budget_timing::secondary(context);
}

pub fn failure(info: &PanicInfo<'_>) -> Option<Record> {
    let suite = ACTIVE_SUITE.load(Ordering::Relaxed);
    (suite != 0)
        .then(|| ids::AFNSYTS003E(suite, info.location().map_or(0, |location| location.line())))
}

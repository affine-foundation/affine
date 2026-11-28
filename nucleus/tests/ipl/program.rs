// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::hal::zarch::cpu::{
    ctlreg::Cr0,
    diag, fixup,
    interrupt::{IrqContext, wait::interrupt_wait_return},
    irq, percpu,
    psw::{PswMask, ZPsw},
    sigp,
    types::RegisterPair,
};
use crate::{
    hal::zarch::cpu::clock::{
        TimingFacilities, TodTicks,
        timer::{TimerError, TimerInterrupt},
    },
    sync::KernelContext,
};
use core::{
    arch::asm,
    mem::offset_of,
    num::NonZeroU16,
    sync::atomic::{AtomicU8, Ordering},
};

pub fn run(context: &mut KernelContext<'_>) {
    check_io_decode();
    check_external_return();
    check_timer_dispatch(context);
    const UNSUPPORTED_DIAG: u16 = 0x0fff;
    let (mut rx, mut ry) = (7, 11);
    let mut rx_pair = RegisterPair { even: 7, odd: 13 };
    let mut ry_pair = RegisterPair { even: 11, odd: 17 };
    // Hercules rejects this function before accessing any operands.
    unsafe {
        assert_eq!(diag::diagnose::<UNSUPPORTED_DIAG>(&mut rx, &mut ry), None);
        assert_eq!(
            diag::diagnose_pairs::<UNSUPPORTED_DIAG>(&mut rx_pair, &mut ry_pair),
            None
        );
    }
    assert_eq!((rx, ry), (7, 11));
    assert_eq!((rx_pair.even, rx_pair.odd), (7, 13));
    assert_eq!((ry_pair.even, ry_pair.odd), (11, 17));
    let resumed_address: u64;
    let saved_address: u64;
    let resume_address: u64;
    let mut registers = RegisterSnapshots::default();
    // Hercules recognizes the unassigned two-byte opcode as an operation
    // exception. Its program-old PSW points past the opcode.
    unsafe {
        asm!(
            "larl {saved},2f",
            "larl {resume},3f",
            "lghi %r0,-1",
            "ltgr %r0,%r0",
            "stmg %r0,%r15,0({before})",
            ".short 0",
            "2: lghi {resumed},0",
            "j 4f",
            "3: stmg %r0,%r15,0({after})",
            "larl {resumed},3b",
            "ipm {condition}",
            "4:",
            fixup::entry!("2b", "3b", "{operation}"),
            operation = const fixup::OPERATION_EXCEPTION,
            before = in(reg_addr) registers.before.as_mut_ptr(),
            after = in(reg_addr) registers.after.as_mut_ptr(),
            saved = out(reg) saved_address,
            resume = out(reg) resume_address,
            resumed = lateout(reg) resumed_address,
            condition = lateout(reg) registers.condition,
            out("r0") _,
            options(nostack),
        );
    }
    assert_eq!(resumed_address, resume_address);
    registers.check();

    let mut psw = ZPsw {
        mask: PswMask::KERNEL_DAT,
        address: saved_address,
    };
    assert!(!fixup::apply(&mut psw, fixup::SPECIFICATION_EXCEPTION));
    assert_eq!(psw.address, saved_address);
    psw.mask = psw.mask.with_problem_state(true);
    assert!(!fixup::apply(&mut psw, fixup::OPERATION_EXCEPTION));
    assert_eq!(psw.address, saved_address);

    let controls = unsafe { Cr0::read() };
    if controls.afp_register_control() && controls.vector_enablement_control() {
        check_vector_return();
    }
}

fn check_io_decode() {
    use crate::hal::zarch::cpu::interrupt::IoInterruption;

    // SID has SSID=2 and subchannel 0x1234 in the PoP lowcore format.
    let sid = (2u32 << 17) | 0x1234;
    let mut bytes = [0u8; 12];
    bytes[..4].copy_from_slice(&sid.to_be_bytes());
    bytes[4..8].copy_from_slice(&0x0102_0304u32.to_be_bytes());
    bytes[8..].copy_from_slice(&(0b101u32 << 27 | 0x55).to_be_bytes());
    let interruption = IoInterruption::decode(&bytes);
    assert_eq!(
        interruption,
        IoInterruption {
            subchannel_set: 2,
            subchannel: 0x1234,
            parameter: 0x0102_0304,
            interruption_id: 0x2800_0055,
        }
    );
    assert_eq!(interruption.interruption_subclass(), 5);
    assert_eq!(interruption.vector(), 0x85);
}

fn check_timer_dispatch(context: &mut KernelContext<'_>) {
    static COMPARATOR_CALLS: AtomicU8 = AtomicU8::new(0);
    static CPU_TIMER_CALLS: AtomicU8 = AtomicU8::new(0);

    fn comparator(context: &IrqContext) {
        assert!(context.cpu().is_some());
        assert!(!irq::external_enabled());
        assert!(!unsafe { Cr0::read() }.clock_comparator_ssm());
        COMPARATOR_CALLS.fetch_add(1, Ordering::Relaxed);
    }

    fn cpu_timer(context: &IrqContext) {
        assert!(context.cpu().is_some());
        assert!(!irq::external_enabled());
        assert!(!unsafe { Cr0::read() }.cpu_timer_ssm());
        CPU_TIMER_CALLS.fetch_add(1, Ordering::Relaxed);
    }

    let control = unsafe { Cr0::read() };
    assert!(!control.clock_comparator_ssm() && !control.cpu_timer_ssm());
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let due = timing.read_tod().unwrap().value;
    irq::with_disabled(|| {
        let source = TimerInterrupt::ClockComparator;
        source.arm(context, due, comparator).unwrap();
        assert_eq!(
            source.arm(context, due, comparator),
            Err(TimerError::AlreadyArmed(source))
        );
        assert!(source.cancel(context));
    });
    assert_eq!(COMPARATOR_CALLS.load(Ordering::Relaxed), 0);
    assert!(!TimerInterrupt::ClockComparator.cancel(context));
    assert_eq!(
        TimerInterrupt::CpuTimer.arm(context, TodTicks(0), cpu_timer),
        Err(TimerError::InvalidCpuDuration)
    );
    TimerInterrupt::ClockComparator
        .arm(context, due, comparator)
        .unwrap();
    TimerInterrupt::CpuTimer
        .arm(context, TodTicks::from_ns_ceil(100_000).unwrap(), cpu_timer)
        .unwrap();
    // Spend CPU time here so the test also works on machines that stop
    // decrementing the CPU timer in wait state.
    for _ in 0..1_000_000 {
        if COMPARATOR_CALLS.load(Ordering::Relaxed) != 0
            && CPU_TIMER_CALLS.load(Ordering::Relaxed) != 0
        {
            break;
        }
        core::hint::spin_loop();
    }
    assert_eq!(COMPARATOR_CALLS.load(Ordering::Relaxed), 1);
    assert_eq!(CPU_TIMER_CALLS.load(Ordering::Relaxed), 1);
    let control = unsafe { Cr0::read() };
    assert!(!control.clock_comparator_ssm() && !control.cpu_timer_ssm());
    assert!(irq::external_enabled());
}

#[derive(Default)]
struct RegisterSnapshots {
    before: [u64; 16],
    after: [u64; 16],
    condition: u32,
}

impl RegisterSnapshots {
    fn check(self) {
        assert_eq!(self.before, self.after);
        assert_eq!((self.condition >> 28) & 3, 1);
    }
}

fn check_external_return() {
    let cpu = percpu::current().unwrap();
    let mut registers = RegisterSnapshots::default();
    let mut saved_access_regs = [0u32; 16];
    let access_regs = core::array::from_fn::<_, 16, _>(|index| 0x1000 + index as u32);
    let mut returned_access_regs = [0u32; 16];
    let wait = ZPsw {
        mask: PswMask::KERNEL_DAT
            .with_external_mask(true)
            .with_wait_state(true)
            .with_condition_code(1),
        address: interrupt_wait_return as *const () as u64,
    };

    irq::with_disabled(|| unsafe {
        // Pending delivery is enabled by LPSWE. The test wake path returns
        // through r14 with the interrupted GPRs, ARs and PSW condition code.
        sigp::issue_bounded(
            cpu.address,
            sigp::Order::ExternalCall,
            NonZeroU16::new(256).unwrap(),
        )
        .unwrap();
        asm!(
            "stam %a0,%a15,0({saved_ars})",
            "lam %a0,%a15,0({ars})",
            "larl %r14,2f",
            "stmg %r0,%r15,0({before})",
            "lpswe 0({wait})",
            "2: stmg %r0,%r15,0({after})",
            "ipm {condition}",
            "stam %a0,%a15,0({returned_ars})",
            "lam %a0,%a15,0({saved_ars})",
            saved_ars = in(reg_addr) saved_access_regs.as_mut_ptr(),
            ars = in(reg_addr) access_regs.as_ptr(),
            returned_ars = in(reg_addr) returned_access_regs.as_mut_ptr(),
            wait = in(reg_addr) &wait,
            before = in(reg_addr) registers.before.as_mut_ptr(),
            after = in(reg_addr) registers.after.as_mut_ptr(),
            condition = out(reg) registers.condition,
            out("r14") _,
            options(nostack),
        );
    });
    registers.check();
    assert_eq!(returned_access_regs, access_regs);
}

#[repr(C, align(16))]
#[derive(Default)]
struct VectorState {
    registers: [[u64; 2]; 32],
    fpc: u32,
}

fn check_vector_return() {
    let mut original = VectorState::default();
    let mut returned = VectorState::default();
    let expected = VectorState {
        registers: core::array::from_fn(|index| [index as u64 + 1, !(index as u64)]),
        fpc: 1,
    };
    // The test runs only with AFP and vector instructions enabled. Restore
    // the original registers within the same asm block before returning to Rust.
    unsafe {
        asm!(
            ".machine push",
            ".machine z13",
            "vstm %v0,%v15,0({original})",
            "vstm %v16,%v31,{upper}({original})",
            "stfpc {fpc}({original})",
            "vlm %v0,%v15,0({expected})",
            "vlm %v16,%v31,{upper}({expected})",
            "lfpc {fpc}({expected})",
            ".short 0",
            "2: vstm %v0,%v15,0({returned})",
            "vstm %v16,%v31,{upper}({returned})",
            "stfpc {fpc}({returned})",
            "vlm %v0,%v15,0({original})",
            "vlm %v16,%v31,{upper}({original})",
            "lfpc {fpc}({original})",
            ".machine pop",
            fixup::entry!("2b", "2b", "{operation}"),
            operation = const fixup::OPERATION_EXCEPTION,
            upper = const size_of::<[[u64; 2]; 16]>(),
            fpc = const offset_of!(VectorState, fpc),
            original = in(reg_addr) &mut original,
            expected = in(reg_addr) &expected,
            returned = in(reg_addr) &mut returned,
            options(nostack),
        );
    }
    assert_eq!(returned.registers, expected.registers);
    assert_eq!(returned.fpc, expected.fpc);
}

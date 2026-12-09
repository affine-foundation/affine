// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    art::ArtContext,
    clock::timer::{DispatchTimer, TimerInterrupt},
    ctlreg::{Cr0, Cr1, Cr2, Cr3, Cr5, Cr7},
    interrupt::InterruptFrame,
    ipi::purge_local_alb,
    lowcore::Lowcore,
    percpu::PerCpu,
    program_call::ProgramCall,
    program_fault::ProgramFault,
    psw::{PswMask, ZPsw},
    types,
};
use crate::sys::device;
use affine_uf::{
    address::{VirtAddr, VirtRange},
    fault::Edits,
    object::{Handle, Rights},
    status::StatusCode,
};
use affine_messages::{Diagnostic, Record, ids};
use core::{
    arch::{asm, global_asm},
    mem::offset_of,
    ptr,
    sync::atomic::{AtomicPtr, Ordering},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    Interrupted,
    SliceExpired,
    RetryContended,
    ObjectCall {
        call: crate::sys::syscall::Call,
        contended: bool,
    },
    Yield,
    Exit(u64),
    ThreadControl {
        handle: Handle,
        operation: ThreadOperation,
    },
    Port {
        handle: Handle,
        operation: PortOperation,
    },
    Device {
        handle: Handle,
        operation: device::Operation,
    },
    FutexWait {
        handle: Handle,
        offset: u64,
        expected: u64,
    },
    SpaceUnmap {
        handle: Handle,
        target: UnmapTarget,
    },
    SpaceEdit {
        handle: Handle,
        edit: SpaceEdit,
    },
    CSpaceGrow {
        handle: Handle,
        slots: u32,
    },
    CSpaceCreate(crate::sys::objects::CSpaceCreation),
    Capability {
        handle: Handle,
        close: bool,
    },
    Fault(ProgramFault),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnmapTarget {
    Single(VirtAddr),
    Range(VirtRange),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpaceEdit {
    Protect {
        address: VirtAddr,
        region: Handle,
        rights: Rights,
    },
    Replace {
        address: VirtAddr,
        region: Handle,
        expected: u64,
        rights: Rights,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThreadOperation {
    Start,
    Stop,
    Resume,
    Kill,
    SetPriority(u8),
    ReadRegisters,
    ReadWait,
    CancelWait(u64),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PortOperation {
    Call {
        words: [u64; 3],
        deadline: u64,
    },
    CallRecord {
        address: u64,
        length: u64,
        deadline: u64,
    },
    Send {
        words: [u64; 2],
        deadline: u64,
    },
    Receive {
        deadline: u64,
    },
    ReceiveRecord {
        address: u64,
        capacity: u64,
        slots: u64,
        deadline: u64,
    },
    Reply([u64; 3]),
    SignalWait {
        deadline: u64,
    },
    CallInfo,
    DetachReply(u32),
    ReplyReceive {
        words: [u64; 3],
        port: Handle,
    },
    FaultInfo,
    FaultMapRetry {
        space: Handle,
        region: Handle,
        offset: u64,
        rights: Rights,
    },
    FaultReply {
        action: u64,
        edits: [u64; 3],
    },
}

pub struct Slice {
    pub event: Event,
}

#[derive(Debug)]
pub enum DispatchError {
    Active,
    VectorUnavailable,
}

impl Diagnostic for DispatchError {
    fn record(&self) -> Record {
        match self {
            Self::Active => ids::AFNSYEX008E,
            Self::VectorUnavailable => ids::AFNSYEX010E,
        }
    }
}

/// Access-list state selected for one user execution domain.  The primary
/// ASTE is refreshed from CR1 immediately before entry, while the DUCT remains
/// private to the executing Thread.
pub trait AccessList {
    fn duct_origin(&self) -> u32;
    fn primary_origin(&self) -> u32;
    fn prepare_primary(&mut self, asce: u64);
}

impl<'a, 'ipl> AccessList for ArtContext<'a, 'ipl> {
    fn duct_origin(&self) -> u32 {
        self.duct_origin()
    }

    fn primary_origin(&self) -> u32 {
        self.primary_origin()
    }

    fn prepare_primary(&mut self, asce: u64) {
        self.prepare_primary(asce)
    }
}

#[repr(C, align(16))]
#[derive(Default)]
struct VectorState {
    registers: [[u64; 2]; 32],
    fpc: u32,
}

impl VectorState {
    unsafe fn read(&mut self) {
        unsafe {
            asm!(
                ".machine push", ".machine z13",
                "vstm %v0,%v15,0({state})",
                "vstm %v16,%v31,{high}({state})",
                "stfpc {fpc}({state})",
                ".machine pop",
                state = in(reg_addr) self,
                high = const size_of::<[[u64; 2]; 16]>(),
                fpc = const offset_of!(Self, fpc),
                options(nostack, preserves_flags),
            );
        }
    }

    unsafe fn write(&self) {
        unsafe {
            asm!(
                ".machine push", ".machine z13",
                "vlm %v0,%v15,0({state})",
                "vlm %v16,%v31,{high}({state})",
                "lfpc {fpc}({state})",
                ".machine pop",
                state = in(reg_addr) self,
                high = const size_of::<[[u64; 2]; 16]>(),
                fpc = const offset_of!(Self, fpc),
                options(nostack, preserves_flags, readonly),
            );
        }
    }
}

pub struct Context {
    frame: InterruptFrame,
    vector: VectorState,
}

impl Context {
    pub fn new(entry: VirtAddr, stack: VirtAddr, args: [u64; 5]) -> Self {
        let mut gprs = [0; 16];
        gprs[2..=6].copy_from_slice(&args);
        gprs[15] = stack.get();
        Self {
            frame: InterruptFrame {
                psw: ZPsw {
                    mask: PswMask::KERNEL
                        .with_dat_mode(true)
                        .with_external_mask(true)
                        .with_io_mask(true)
                        .with_problem_state(true),
                    address: entry.get(),
                },
                gprs,
                access_regs: [0; 16],
            },
            vector: VectorState::default(),
        }
    }

    pub fn syscall_return(&mut self, status: StatusCode, values: [u64; 3]) {
        self.frame.gprs[2] = u64::from(status.raw());
        self.frame.gprs[3..=5].copy_from_slice(&values);
    }

    pub fn port_return(&mut self, status: StatusCode, words: [u64; 3], token: u64) {
        self.syscall_return(status, words);
        self.frame.gprs[6] = token;
    }

    pub fn edit_fault_context(&mut self, edits: Edits) {
        if let Some(instruction) = edits.instruction {
            self.frame.psw.address = instruction;
        }
        if let Some(stack) = edits.stack {
            self.frame.gprs[15] = stack;
        }
    }

    pub fn instruction_and_stack(&self) -> [u64; 2] {
        [self.frame.psw.address, self.frame.gprs[15]]
    }

    /// Runs with the paired primary ASCE and CSpace installed. The caller
    /// owns the CPU and holds its dispatch timer with interrupts masked.
    /// Execute the saved user continuation without holding Rust references
    /// across the user transition. An SVC can re-enter the kernel while the
    /// continuation is suspended, so both state objects remain raw pointers
    /// for the duration of `enter_user`.
    pub(crate) unsafe fn run_raw<A: AccessList>(
        context: *mut Self,
        timer: &DispatchTimer<'_>,
        access: *mut A,
        program_call: Option<&ProgramCall<'_, '_>>,
    ) -> Result<Slice, DispatchError> {
        let cpu = timer.cpu();
        let cr0 = unsafe { Cr0::read() };
        if !cr0.afp_register_control() || !cr0.vector_enablement_control() {
            return Err(DispatchError::VectorUnavailable);
        }

        let mut run = Run {
            supervisor: Supervisor {
                stack: 0,
                access_regs: [0; 16],
            },
            result: None,
        };
        let run_ptr = &raw mut run;
        cpu.active_user
            .0
            .compare_exchange(
                ptr::null_mut(),
                run_ptr,
                Ordering::Release,
                Ordering::Relaxed,
            )
            .map_err(|_| DispatchError::Active)?;

        let cr2 = unsafe { Cr2::read() };
        let cr3 = unsafe { Cr3::read() };
        let cr5 = unsafe { Cr5::read() };
        let cr7 = unsafe { Cr7::read() };
        let mut supervisor_vector = VectorState::default();
        let (duct_origin, primary_origin) = {
            let access = unsafe { &mut *access };
            access.prepare_primary(unsafe { Cr1::read() }.into_bits());
            (access.duct_origin(), access.primary_origin())
        };
        unsafe {
            Cr2::new()
                .with_dispatch_unit_ctl_table_origin(duct_origin)
                .write();
            Cr3::new().with_psw_key_mask(0x8000).write();
            Cr5::new().with_primary_asn_origin(primary_origin).write();
            Cr7::from(Cr1::read().0).write();
            purge_local_alb();
            cr0.with_transactional_exec_control(false)
                .with_measurement_cnt_extr_auth_ctl(false)
                .write();
            supervisor_vector.read();
            (*context).vector.write();
        }

        if timer.expired() {
            // Setup consumed the slice. The saved user context can resume
            // after the scheduler replenishes its Budget or turn.
            let slice = Slice { event: Event::SliceExpired };
            unsafe { (*run_ptr).result = Some(((*context).frame, slice)) };
        } else {
            timer.with_user_delivery(|| {
                let enter =
                    || unsafe { enter_user(&(*context).frame, &raw mut (*run_ptr).supervisor) };
                if let Some(program_call) = program_call {
                    unsafe { program_call.run(enter) };
                } else {
                    enter();
                }
            });
            unsafe { (*context).vector.read() };
        }

        unsafe {
            supervisor_vector.write();
            cr0.write();
            cr2.write();
            cr3.write();
            cr5.write();
            cr7.write();
            purge_local_alb();
        }
        cpu.active_user.0.store(ptr::null_mut(), Ordering::Release);
        let Some((frame, slice)) = run.result else {
            crate::sys::panic::terminate(Some(ids::AFNSYEX008E));
        };
        unsafe { (*context).frame = frame };
        Ok(slice)
    }
}

#[repr(C)]
struct Supervisor {
    stack: u64,
    access_regs: [u32; 16],
}

struct Run {
    supervisor: Supervisor,
    result: Option<(InterruptFrame, Slice)>,
}

pub(super) struct ActiveUser(AtomicPtr<Run>);

impl ActiveUser {
    pub(super) const fn new() -> Self {
        Self(AtomicPtr::new(ptr::null_mut()))
    }
}

pub(super) struct UserEntry<'a> {
    run: &'a mut Run,
}

impl UserEntry<'_> {
    /// Only the synchronous handler for the executing CPU may borrow the
    /// suspended record before returning to its supervisor continuation.
    pub(super) unsafe fn capture(cpu: &PerCpu, frame: &InterruptFrame) -> Option<Self> {
        if !frame.psw.mask.problem_state() {
            return None;
        }
        let run = unsafe { cpu.active_user.0.load(Ordering::Acquire).as_mut() }?;
        Some(Self { run })
    }

    pub(super) fn finish(self, frame: &mut InterruptFrame, event: Event) {
        self.run.result = Some((*frame, Slice { event }));
        frame.psw = ZPsw {
            mask: PswMask::KERNEL_DAT,
            address: return_from_user as *const () as u64,
        };
        frame.gprs[15] = self.run.supervisor.stack;
        frame.access_regs = self.run.supervisor.access_regs;
    }

    pub(super) fn finish_svc(
        self,
        frame: &mut InterruptFrame,
        event: Event,
        cpu: &PerCpu,
        signal_deadline: u64,
    ) {
        if event != Event::Interrupted {
            self.finish(frame, event);
        } else if TimerInterrupt::store_cpu_timer() <= 0 {
            self.finish(frame, Event::SliceExpired);
        } else if cpu.wakes.pending() || cpu.signal_timers.deadline() < signal_deadline {
            // Local work needs a scheduling decision before user return.
            // An interruption preserves the rest of the running thread's turn.
            self.finish(frame, Event::Interrupted);
        }
    }
}

unsafe extern "C" {
    fn enter_user(frame: &InterruptFrame, supervisor: *mut Supervisor);
    fn return_from_user();
}

global_asm!(
    include_str!("../asm/user.S"),
    save_area = const types::SF_GPRS,
    supervisor_stack = const offset_of!(Supervisor, stack),
    supervisor_ars = const offset_of!(Supervisor, access_regs),
    user_ars = const offset_of!(InterruptFrame, access_regs),
    user_gprs = const offset_of!(InterruptFrame, gprs),
    return_psw = const offset_of!(Lowcore, return_psw_temp),
);

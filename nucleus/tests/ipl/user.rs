// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    hal::zarch::cpu::{
        clock::{MONOTONIC_CLOCK, TimingFacilities},
        fixup, interrupt,
        interrupt::entry::InterruptFrame,
        inventory::CPUS,
        ipi,
        lowcore::Lowcore,
        psw::{PswMask, ZPsw},
        spin, types,
    },
    mm::{
        boot::PAGE_SIZE,
        dat::{AddressSpace, Dat, PRIVATE_PAGE_TABLE_CHARGE, Permissions, Root},
        frames::FrameAllocator,
        lineage::{
            Lineage, RECORDS_PER_PAGE, RELEASE_BATCH, Revocation, RevocationStep, SweepStep,
        },
        region::{Region, RegionRef},
    },
    sync::KernelContext,
    sys::{objects::ObjectSpace, syscall},
};
use affine_uf::{
    address::VirtAddr,
    fault::Actions,
    machine::{ExecutionFlags, INTERFACE_VERSION, MachineInfo},
    object::{CSpaceSize, Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        BUDGET_CONFIG, CAP_DROP, CAP_DUP, CAP_MOVE, CSPACE_GROW, MACHINE_INFO,
        MACHINE_INFO_DAT_LIMITS, MACHINE_INFO_RETIREMENT_LIMITS, OBJ_CLOSE,
        OBJ_CREATE, OBJ_INFO, POOL_MERGE, POOL_SPLIT, POOL_USAGE, REGION_INFO, REGION_LOAD,
        REGION_MERGE, REGION_SPLIT, REGION_ZERO, SPACE_MAP, SPACE_PROTECT, SPACE_QUERY,
        SPACE_REPLACE,
        SPACE_UNMAP, THREAD_SET_FAULT, TIME_NOW,
    },
};
use core::{
    arch::global_asm,
    mem::offset_of,
    ptr, slice,
    sync::atomic::{AtomicBool, AtomicPtr, Ordering},
};

const CODE_BASE: u64 = 0x0010_0000;
const USER_PSW: PswMask = PswMask::KERNEL
    .with_dat_mode(true)
    .with_problem_state(true)
    .with_condition_code(1);

#[repr(C)]
struct SupervisorState {
    stack: u64,
    access_regs: [u32; 16],
}

struct Run {
    supervisor: SupervisorState,
    saved_address: u64,
    returned: Option<InterruptFrame>,
}

static RUN: AtomicPtr<Run> = AtomicPtr::new(ptr::null_mut());

struct SignalRevocation<'a, 'ipl> {
    branch: &'a Lineage<'a, 'ipl>,
    epoch: u64,
    done: AtomicBool,
}

static SIGNAL_REVOCATION: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());

pub fn secondary(context: &mut KernelContext<'_>) {
    let peer = CPUS
        .online_cpus()
        .find(|cpu| cpu.logical_id != CPUS.bsp_id())
        .unwrap();
    if context.cpu().logical_id != peer.logical_id {
        return;
    }
    interrupt::wait_for_ipl_test(|| !SIGNAL_REVOCATION.load(Ordering::Acquire).is_null());
    let request = SIGNAL_REVOCATION
        .load(Ordering::Acquire)
        .cast::<SignalRevocation<'_, '_>>();
    // The BSP holds the request and the branch until observing done.
    let request = unsafe { request.as_ref() }.unwrap();
    assert!(request.branch.detach_use(context, request.epoch));
    request.done.store(true, Ordering::Release);
}

unsafe extern "C" {
    fn ipl_enter_user(frame: &InterruptFrame, supervisor: *mut SupervisorState);
    fn ipl_return_from_user();
    static ipl_user_start: u8;
    static ipl_user_svc_zero: u8;
    static ipl_user_svc_other: u8;
    static ipl_user_svc_zero_saved: u8;
    static ipl_user_svc_other_saved: u8;
    static ipl_user_end: u8;
}

global_asm!(
    include_str!("user.S"),
    save_area = const types::SF_GPRS,
    kernel_stack = const offset_of!(SupervisorState, stack),
    kernel_access_regs = const offset_of!(SupervisorState, access_regs),
    return_psw = const offset_of!(Lowcore, return_psw_temp),
    psw_size = const size_of::<ZPsw>(),
    access_regs = const offset_of!(InterruptFrame, access_regs),
    gprs = const offset_of!(InterruptFrame, gprs),
);

fn code_address(symbol: *const u8) -> u64 {
    CODE_BASE + (symbol.addr() - (&raw const ipl_user_start).addr()) as u64
}

pub fn run(
    context: &mut KernelContext<'_>,
    frames: &FrameAllocator<'_>,
    dat: &Dat,
    extent: Region,
    staged_root: bool,
) {
    let (mut region, data) = extent.split(PAGE_SIZE).unwrap();
    let code = &raw const ipl_user_start;
    let size = (&raw const ipl_user_end).addr() - code.addr();
    // The assembly symbols delimit the complete position-independent program.
    dat.initialize_region_page(&mut region, unsafe { slice::from_raw_parts(code, size) })
        .unwrap();
    let owner = region.share(context, &frames.root_pool()).unwrap();
    let mut space = dat
        .new_space(&frames.root_pool(), context, Root::Segment)
        .unwrap();
    space
        .map_region(
            context,
            VirtAddr::new(CODE_BASE),
            &owner,
            Permissions::ReadExecute,
        )
        .unwrap();

    let [status, version, flags, page_bytes] = space
        .with_primary(context, || call(MACHINE_INFO, 0, [0; 4], false))
        .unwrap();
    let info = MachineInfo::from_words([version, flags, page_bytes]);
    assert_eq!(status, u64::from(StatusCode::OK.raw()));
    assert_eq!(info.version, INTERFACE_VERSION);
    assert_eq!(info.base_page_bytes, PAGE_SIZE);
    assert_eq!(
        space
            .with_primary(context, || {
                call(MACHINE_INFO, 0, [MACHINE_INFO_RETIREMENT_LIMITS, 0, 0, 0], false)
            })
            .unwrap(),
        [u64::from(StatusCode::OK.raw()), 16, 0, 0],
    );
    assert_eq!(
        space
            .with_primary(context, || {
                call(MACHINE_INFO, 0, [MACHINE_INFO_DAT_LIMITS, 0, 0, 0], false)
            })
            .unwrap(),
        [
            u64::from(StatusCode::OK.raw()),
            crate::mm::dat::LIVE_EDIT_PURGE_PASS_LIMIT as u64,
            0,
            0,
        ],
    );
    let root_checks =
        ExecutionFlags::ROOT_LAYOUT_VALIDATED | ExecutionFlags::ROOT_BACKING_INITIALIZED;
    assert_eq!(
        info.execution & root_checks,
        if staged_root {
            root_checks
        } else {
            ExecutionFlags::empty()
        },
    );
    assert_eq!(
        info.execution
            .contains(ExecutionFlags::INSTRUCTION_EXECUTION_PROTECTION),
        dat.has_execute_protection()
    );
    for selector in [MACHINE_INFO, TIME_NOW] {
        assert_eq!(
            space
                .with_primary(context, || call(selector, 0, [0, 0, 0, 1], false))
                .unwrap(),
            [u64::from(StatusCode::INVALID_ARGUMENT.raw()), 0, 0, 0]
        );
    }

    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let before = MONOTONIC_CLOCK.elapsed_ns(&timing).unwrap();
    let now = space
        .with_primary(context, || call(TIME_NOW, 0, [0; 4], false))
        .unwrap();
    let after = MONOTONIC_CLOCK.elapsed_ns(&timing).unwrap();
    assert_eq!(now[0], u64::from(StatusCode::OK.raw()));
    assert!((before..=after).contains(&now[1]));
    assert_eq!(now[2..], [0, 0]);

    let unsupported = [u64::from(StatusCode::UNSUPPORTED.raw()), 0, 0, 0];
    // High bits in R1 must not alias a valid selector. A nonzero SVC
    // immediate must be rejected even when R1 names a valid operation.
    assert_eq!(
        space
            .with_primary(context, || call(TIME_NOW | (1 << 32), 0, [0; 4], false))
            .unwrap(),
        unsupported
    );
    assert_eq!(
        space
            .with_primary(context, || call(TIME_NOW, 0, [0; 4], true))
            .unwrap(),
        unsupported
    );
    let mut second = dat
        .new_space(&frames.root_pool(), context, Root::Segment)
        .unwrap();
    second
        .map_region(
            context,
            VirtAddr::new(CODE_BASE),
            &owner,
            Permissions::ReadExecute,
        )
        .unwrap();
    object_calls(context, frames, dat, &space, &second);
    lineage_calls(context, frames, dat, &space);
    mapping_calls(context, frames, dat, &space, &owner);
    region_calls(context, frames, dat, &space, data);
    second.destroy(context);
    space.destroy(context);
    let mut region = owner.try_unwrap(context).ok().unwrap();
    dat.initialize_region_page(&mut region, &[]).unwrap();
}

fn lineage_calls<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    code: &AddressSpace<'a, 'ipl>,
) {
    let before = frames.root_usage(context);
    let (mut objects, root) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 4, 4).unwrap();
    let baseline = frames.root_usage(context).charged_bytes;
    assert_eq!(objects.access().ancestry(root), Ok((None, 0)));
    let transfer = objects
        .access()
        .prepare_ipc_capability(context, root, Rights::QUERY)
        .unwrap();
    let branch = objects
        .access()
        .test_lineage(root)
        .unwrap()
        .admit()
        .unwrap();
    let epoch = branch.begin_revocation(context).unwrap();
    assert_eq!(
        transfer.lineage().check_live(),
        Err(StatusCode::CAP_REVOKED)
    );
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::Retained));
    crate::sys::objects::retire_capability(context, transfer);
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::Continue));
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::End));
    branch.complete_revocation(context, epoch).unwrap();
    branch.release(context);

    let invoke = |context: &mut KernelContext<'_>,
                  objects: &mut ObjectSpace<'a, 'ipl>,
                  selector,
                  handle: Handle,
                  args| {
        syscall::with_user_objects(context, code, objects, || {
            call(selector, handle.raw(), args, false)
        })
        .unwrap()
    };
    let rights = u64::from((Rights::QUERY | Rights::DUP).bits());
    let dup =
        |context: &mut KernelContext<'_>, objects: &mut ObjectSpace<'a, 'ipl>, source, slot| {
            let [status, raw, ..] = invoke(context, objects, CAP_DUP, source, [slot, rights, 0, 0]);
            assert_eq!(status, 0);
            Handle::from_raw(raw)
        };
    let mut leaf = dup(context, &mut objects, root, 1);
    let (identity, _) = objects.access().ancestry(root).unwrap();
    assert!(identity.is_some());
    assert_eq!(objects.access().ancestry(leaf), Ok((identity, 1)));
    assert_eq!(
        frames.root_usage(context).charged_bytes,
        baseline + PAGE_SIZE
    );

    let depth_limit = RECORDS_PER_PAGE + 1;
    for depth in 2..=depth_limit {
        let next = dup(context, &mut objects, leaf, u64::from(3 - leaf.index()));
        assert_eq!(
            invoke(context, &mut objects, CAP_DROP, leaf, [0; 4]),
            [0; 4]
        );
        assert_eq!(
            objects.access().ancestry(leaf),
            Err(StatusCode::INVALID_HANDLE)
        );
        leaf = next;
        assert_eq!(objects.access().ancestry(leaf), Ok((identity, depth)));
    }
    assert_eq!(
        frames.root_usage(context).charged_bytes,
        baseline + 2 * PAGE_SIZE
    );

    let [status, cspace_pool, ..] = invoke(
        context,
        &mut objects,
        POOL_SPLIT,
        root,
        [
            3 * PAGE_SIZE,
            u64::from(3 - leaf.index()),
            u64::from(Rights::MANAGE.bits()),
            0,
        ],
    );
    assert_eq!(status, 0);
    let cspace_pool = Handle::from_raw(cspace_pool);
    let [status, table, ..] = invoke(
        context,
        &mut objects,
        OBJ_CREATE,
        cspace_pool,
        [
            ObjectType::CSpace as u64,
            3,
            u64::from(Rights::MANAGE.bits()),
            CSpaceSize {
                initial: 1,
                maximum: 1,
            }
            .raw(),
        ],
    );
    assert_eq!(status, 0);
    assert_eq!(
        invoke(context, &mut objects, OBJ_CLOSE, cspace_pool, [0; 4]),
        [0; 4]
    );
    let [status, nested, ..] = invoke(context, &mut objects, CAP_MOVE, leaf, [0, table, 0, 0]);
    assert_eq!(status, 0);
    assert_eq!(
        invoke(context, &mut objects, CAP_DROP, root, [0; 4]),
        [0; 4]
    );
    let [status, moved, ..] = invoke(
        context,
        &mut objects,
        CAP_MOVE,
        Handle::from_raw(nested),
        [table, 0, 0, 0],
    );
    assert_eq!(status, 0);
    let moved = Handle::from_raw(moved);
    assert_ne!(moved, root);
    assert_eq!(
        objects.access().ancestry(moved),
        Ok((identity, depth_limit))
    );
    assert_eq!(
        invoke(context, &mut objects, CAP_DROP, moved, [0; 4]),
        [0; 4]
    );
    assert_eq!(
        invoke(
            context,
            &mut objects,
            OBJ_CLOSE,
            Handle::from_raw(table),
            [0; 4]
        ),
        [0; 4]
    );
    assert_eq!(
        frames.root_usage(context).charged_bytes,
        baseline + PAGE_SIZE
    );
    for _ in 0..depth_limit.div_ceil(RELEASE_BATCH) {
        if !frames.reclaim_lineage_batch(context) {
            break;
        }
    }
    assert_eq!(frames.root_usage(context).charged_bytes, baseline);
    objects.destroy(context);
    assert_eq!(frames.root_usage(context), before);

    // Exercise a barrier through the same authorization and derivation
    // calls userspace uses. Only the selected branch turns stale.
    let (mut objects, root) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 6, 6).unwrap();
    let parent = dup(context, &mut objects, root, 1);
    let child = dup(context, &mut objects, parent, 2);
    let grandchild = dup(context, &mut objects, child, 3);
    let sibling = dup(context, &mut objects, root, 4);
    let [status, table, ..] = invoke(
        context,
        &mut objects,
        OBJ_CREATE,
        root,
        [
            ObjectType::CSpace as u64,
            5,
            u64::from(Rights::MANAGE.bits()),
            CSpaceSize {
                initial: 1,
                maximum: 1,
            }
            .raw(),
        ],
    );
    assert_eq!(status, 0);
    let [status, nested, ..] = invoke(
        context,
        &mut objects,
        CAP_MOVE,
        grandchild,
        [0, table, 0, 0],
    );
    assert_eq!(status, 0);
    let table = Handle::from_raw(table);
    let nested = Handle::from_raw(nested);
    let branch = objects
        .access()
        .test_lineage(parent)
        .unwrap()
        .admit()
        .unwrap();
    let child_slot = objects
        .access()
        .test_lineage(child)
        .unwrap()
        .slot(context)
        .unwrap();
    // Keep a descendant continuation suspended while the ancestor drains
    // both its slot and its grandchild in the other table.
    let inner = Revocation::begin(context, objects.access().test_lineage(child).unwrap())
        .unwrap()
        .unwrap();
    let epoch = branch.begin_revocation(context).unwrap();
    assert_eq!(branch.begin_revocation(context), Ok(epoch));
    assert_eq!(
        branch.complete_revocation(context, epoch),
        Err(StatusCode::BUSY)
    );
    {
        let handle = child;
        let revoked = [u64::from(StatusCode::CAP_REVOKED.raw()), 0, 0, 0];
        assert_eq!(
            invoke(context, &mut objects, OBJ_INFO, handle, [0; 4]),
            revoked
        );
        assert_eq!(
            invoke(context, &mut objects, CAP_DUP, handle, [3, rights, 0, 0]),
            revoked
        );
        assert_eq!(
            invoke(context, &mut objects, CAP_MOVE, handle, [0, 0, 3, 0]),
            revoked
        );
    }
    assert_eq!(
        branch.sweep(context, epoch),
        Ok(SweepStep::Installed(child_slot))
    );
    assert_eq!(
        branch.sweep(context, epoch),
        Ok(SweepStep::Installed(child_slot))
    );
    assert_eq!(
        objects
            .access()
            .retire_revoked(context, Some(table), child_slot, &branch),
        Ok(false)
    );
    assert_eq!(
        objects
            .access()
            .retire_revoked(context, None, child_slot, &branch),
        Ok(true)
    );
    let replacement = dup(context, &mut objects, sibling, 2);
    assert_ne!(replacement, child);
    assert_eq!(
        objects
            .access()
            .retire_revoked(context, None, child_slot, &branch),
        Ok(false)
    );
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::Continue));
    let Ok(SweepStep::Installed(nested_slot)) = branch.sweep(context, epoch) else {
        panic!("REVOKE LOST THE NESTED CAPABILITY");
    };
    assert_ne!(nested_slot.cspace, child_slot.cspace);
    assert_eq!(nested_slot.handle, nested);
    assert_eq!(
        objects
            .access()
            .retire_revoked(context, None, nested_slot, &branch),
        Ok(false)
    );
    assert_eq!(
        objects
            .access()
            .retire_revoked(context, Some(table), nested_slot, &branch),
        Ok(true)
    );
    assert_eq!(
        objects
            .access()
            .retire_revoked(context, Some(table), nested_slot, &branch),
        Ok(false)
    );
    // Skip the drained candidate and the pre-existing sibling. The
    // replacement was allocated after the cursor's high-water mark.
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::Continue));
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::Continue));
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::End));
    for handle in [root, parent, sibling, replacement] {
        assert_eq!(
            invoke(context, &mut objects, OBJ_INFO, handle, [0; 4])[0],
            0
        );
    }
    assert_eq!(
        invoke(context, &mut objects, CAP_DUP, parent, [3, rights, 0, 0]),
        [u64::from(StatusCode::BUSY.raw()), 0, 0, 0]
    );
    branch.complete_revocation(context, epoch).unwrap();
    assert_eq!(branch.sweep(context, epoch), Err(StatusCode::VALUE_CHANGED));
    branch.release(context);
    let new_child = dup(context, &mut objects, parent, 3);
    assert!(matches!(inner.step(context), RevocationStep::Complete));
    assert_eq!(
        invoke(context, &mut objects, OBJ_INFO, new_child, [0; 4])[0],
        0
    );
    objects.destroy(context);
    assert_eq!(frames.root_usage(context), before);

    let pool = frames.root_pool();
    let storage = pool.allocate_page(context).unwrap();
    let port = crate::sys::port::Port::allocate(context, &pool, true, 0).unwrap();
    let signal = crate::sys::signal::SignalRef::allocate(context, &pool).unwrap();
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let mut origin = Lineage::new();
    let mut branch = origin.derive(context, &storage, None).unwrap();
    let mut sibling = origin.derive(context, &storage, None).unwrap();
    let authority = branch.derive(context, &storage, None).unwrap();
    let sibling_leaf = sibling.derive(context, &storage, None).unwrap();
    signal
        .bind(context, &port, [&origin, &authority], 17, &timing)
        .unwrap();
    authority.release(context);
    let epoch = branch.begin_revocation(context).unwrap();
    let sibling_epoch = sibling.begin_revocation(context).unwrap();
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::Continue));
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::Retained));
    assert_eq!(
        sibling.sweep(context, sibling_epoch),
        Ok(SweepStep::Continue)
    );
    assert_eq!(
        sibling.sweep(context, sibling_epoch),
        Ok(SweepStep::Retained)
    );
    assert!(!sibling.detach_use(context, sibling_epoch));
    assert_eq!(
        branch.complete_revocation(context, epoch),
        Err(StatusCode::BUSY)
    );
    let peer = CPUS
        .online_cpus()
        .find(|cpu| cpu.logical_id != CPUS.bsp_id())
        .unwrap();
    let request = SignalRevocation {
        branch: &branch,
        epoch,
        done: AtomicBool::new(false),
    };
    SIGNAL_REVOCATION.store(ptr::from_ref(&request).cast_mut().cast(), Ordering::Release);
    ipi::signal(peer).unwrap();
    while !request.done.load(Ordering::Acquire) {
        spin::yield_slice(context.cpu());
    }
    SIGNAL_REVOCATION.store(ptr::null_mut(), Ordering::Relaxed);
    assert!(!branch.detach_use(context, epoch));
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::Continue));
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::Continue));
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::End));
    branch.complete_revocation(context, epoch).unwrap();
    sibling_leaf.release(context);
    sibling.complete_revocation(context, sibling_epoch).unwrap();
    signal
        .bind(context, &port, [&origin, &sibling], 23, &timing)
        .unwrap();

    // Authorize just the Pool threshold through a descendant. Its teardown
    // must release that authority while keeping the port binding in place.
    let threshold_authority = branch.derive(context, &storage, None).unwrap();
    signal
        .set_pool_source(context, Some((&pool, [&origin, &threshold_authority])), 0)
        .unwrap();
    threshold_authority.release(context);
    let epoch = branch.begin_revocation(context).unwrap();
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::Continue));
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::Retained));
    assert!(branch.detach_use(context, epoch));
    assert!(!branch.detach_use(context, epoch));
    frames.reclaim_lineage_batch(context);
    branch.complete_revocation(context, epoch).unwrap();
    signal
        .set_pool_source(context, Some((&pool, [&origin, &sibling])), 0)
        .unwrap();

    let timer_authority = branch.derive(context, &storage, None).unwrap();
    let deadline = MONOTONIC_CLOCK.elapsed_ns(&timing).unwrap() + 5_000_000_000;
    signal
        .arm(context, deadline, &timer_authority, &timing)
        .unwrap();
    timer_authority.release(context);
    let epoch = branch.begin_revocation(context).unwrap();
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::Continue));
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::Retained));
    assert_ne!(context.cpu().signal_timers.deadline(), u64::MAX);
    assert!(branch.detach_use(context, epoch));
    assert_eq!(context.cpu().signal_timers.deadline(), u64::MAX);
    assert!(!branch.detach_use(context, epoch));
    branch.complete_revocation(context, epoch).unwrap();

    signal.close(context);
    frames.reclaim_lineage_batch(context);
    port.release(context, |_, _| {});
    sibling.release(context);
    branch.release(context);
    origin.release(context);
    unsafe { storage.release(context) };
    assert_eq!(frames.root_usage(context), before);

    let (mut objects, root) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 4, 4).unwrap();
    let thread_rights = Rights::MANAGE | Rights::QUERY;
    let port_rights = Rights::WRITE | Rights::DUP;
    let thread = objects
        .access()
        .create_thread(context, root, 1, thread_rights)
        .unwrap_or_else(|status| panic!("CREATE_THREAD FAILED WITH STATUS {:?}", status));
    let port = objects
        .access()
        .create_port(context, root, 2, port_rights, 0)
        .unwrap();
    let descendant = objects
        .access()
        .derive_cap(context, port, 3, Rights::WRITE, None)
        .unwrap();
    let fault_binding = [descendant.raw(), u64::from(Actions::RETRY.bits()), 0, 0];
    assert_eq!(
        invoke(
            context,
            &mut objects,
            THREAD_SET_FAULT,
            thread,
            fault_binding
        ),
        [0; 4]
    );
    assert_eq!(
        invoke(context, &mut objects, CAP_DROP, descendant, [0; 4]),
        [0; 4]
    );
    let branch = objects
        .access()
        .test_lineage(port)
        .unwrap()
        .admit()
        .unwrap();
    let epoch = branch.begin_revocation(context).unwrap();
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::Retained));
    assert!(branch.detach_use(context, epoch));
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::Continue));
    assert_eq!(branch.sweep(context, epoch), Ok(SweepStep::End));
    branch.complete_revocation(context, epoch).unwrap();
    branch.release(context);
    let descendant = objects
        .access()
        .derive_cap(context, port, 3, Rights::WRITE, None)
        .unwrap();
    assert_eq!(
        invoke(
            context,
            &mut objects,
            THREAD_SET_FAULT,
            thread,
            [descendant.raw(), 0, 0, 0]
        ),
        [0; 4]
    );
    assert_eq!(
        invoke(context, &mut objects, CAP_DROP, descendant, [0; 4]),
        [0; 4]
    );
    // Final close must unlink the embedded entry before moving the descriptor.
    assert_eq!(
        invoke(context, &mut objects, OBJ_CLOSE, thread, [0; 4]),
        [0; 4]
    );
    objects.destroy(context);
    assert_eq!(frames.root_usage(context), before);

    let limited = frames.root_pool().split(context, 3 * PAGE_SIZE).unwrap();
    let (mut objects, root) = ObjectSpace::bootstrap(context, limited, dat, 2, 2).unwrap();
    assert_eq!(
        invoke(context, &mut objects, CAP_DUP, root, [1, rights, 0, 0]),
        [u64::from(StatusCode::OUT_OF_POOL.raw()), 0, 0, 0]
    );
    assert_eq!(objects.access().ancestry(root), Ok((None, 0)));
    assert_eq!(
        objects.access().ancestry(Handle::new(1, 1)),
        Err(StatusCode::INVALID_HANDLE)
    );
    objects.destroy(context);
    assert_eq!(frames.root_usage(context), before);

    let limited = frames.root_pool().split(context, 2 * PAGE_SIZE).unwrap();
    let backing = limited.allocate_page(context).unwrap();
    let mut origin = Lineage::new();
    let mut leaf = origin.derive(context, &backing, None).unwrap();
    for _ in 2..RECORDS_PER_PAGE - 1 {
        let child = leaf.derive(context, &backing, None).unwrap();
        leaf.release(context);
        leaf = child;
    }
    // One vacant slot remains. First derivation needs two records, so
    // failure must return the provisional root's slot to the slab.
    let mut other = Lineage::new();
    assert!(matches!(
        other.derive(context, &backing, None),
        Err(StatusCode::OUT_OF_POOL)
    ));
    assert_eq!(other.ancestry(), (None, 0));
    let last = leaf.derive(context, &backing, None).unwrap();
    assert_eq!(last.ancestry().1, RECORDS_PER_PAGE - 1);
    origin.release(context);
    leaf.release(context);
    last.release(context);
    other.release(context);
    for _ in 0..RECORDS_PER_PAGE.div_ceil(RELEASE_BATCH) {
        if !frames.reclaim_lineage_batch(context) {
            break;
        }
    }
    assert_eq!(limited.usage(context).unwrap().charged_bytes, PAGE_SIZE);
    unsafe { backing.release(context) };
    limited.close(context);
    assert_eq!(frames.root_usage(context), before);
}

fn object_calls<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    code: &AddressSpace<'a, 'ipl>,
    other_code: &AddressSpace<'a, 'ipl>,
) {
    let initial = frames.root_usage(context);
    let root = frames.root_pool();
    let (mut objects, root_handle) = ObjectSpace::bootstrap(context, root, dat, 4, 4).unwrap();
    let baseline = frames.root_usage(context);
    let reply = |status: StatusCode| [u64::from(status.raw()), 0, 0, 0];
    assert_eq!(
        code.with_primary(context, || call(
            POOL_USAGE,
            root_handle.raw(),
            [0; 4],
            false
        ))
        .unwrap(),
        reply(StatusCode::INVALID_HANDLE)
    );
    let child_pool = frames.root_pool().split(context, 8 * PAGE_SIZE).unwrap();
    let (mut other, other_root) = ObjectSpace::bootstrap(context, child_pool, dat, 2, 2).unwrap();
    assert_eq!(root_handle, other_root);
    assert_eq!(
        syscall::with_user_objects(context, other_code, &mut other, || {
            call(POOL_USAGE, root_handle.raw(), [0; 4], false)
        })
        .unwrap(),
        [0, 8 * PAGE_SIZE, 3 * PAGE_SIZE, 0]
    );
    other.destroy(context);
    assert_eq!(frames.root_usage(context), baseline);

    let mut invoke = |selector, handle: Handle, args| {
        syscall::with_user_objects(context, code, &mut objects, || {
            call(selector, handle.raw(), args, false)
        })
        .unwrap()
    };
    let quota = 5 * PAGE_SIZE;
    let full_rights = u64::from((Rights::MANAGE | Rights::QUERY).bits());
    let query = u64::from(Rights::QUERY.bits());
    assert_eq!(
        invoke(POOL_USAGE, root_handle, [0; 4]),
        [
            0,
            baseline.total_bytes,
            baseline.charged_bytes,
            baseline.delegated_bytes
        ]
    );
    assert_eq!(
        invoke(POOL_SPLIT, root_handle, [quota, 1 << 32, query, 0]),
        reply(StatusCode::INVALID_ARGUMENT)
    );
    assert_eq!(
        invoke(POOL_SPLIT, root_handle, [quota, 1, query, 1]),
        reply(StatusCode::INVALID_ARGUMENT)
    );
    assert_eq!(
        invoke(POOL_SPLIT, root_handle, [quota, 1, 1 << 32, 0]),
        reply(StatusCode::INVALID_ARGUMENT)
    );
    assert_eq!(
        invoke(POOL_SPLIT, root_handle, [u64::MAX, 1, query, 0]),
        reply(StatusCode::OUT_OF_POOL)
    );

    let query_child = Handle::new(1, 1);
    assert_eq!(
        invoke(POOL_SPLIT, root_handle, [quota, 1, query, 0]),
        [0, query_child.raw(), 0, 0]
    );
    assert_eq!(
        invoke(POOL_SPLIT, root_handle, [quota, 1, query, 0]),
        reply(StatusCode::BUSY)
    );
    assert_eq!(invoke(POOL_USAGE, query_child, [0; 4]), [0, quota, 0, 0]);
    assert_eq!(
        invoke(POOL_SPLIT, query_child, [PAGE_SIZE, 2, query, 0]),
        reply(StatusCode::MISSING_RIGHT)
    );
    assert_eq!(
        invoke(POOL_MERGE, root_handle, [query_child.raw(), 0, 0, 0]),
        reply(StatusCode::MISSING_RIGHT)
    );
    assert_eq!(invoke(CAP_DROP, query_child, [0; 4]), [0; 4]);
    assert_eq!(
        invoke(POOL_USAGE, query_child, [0; 4]),
        reply(StatusCode::INVALID_HANDLE)
    );
    assert_eq!(
        invoke(POOL_USAGE, root_handle, [0; 4]),
        [
            0,
            baseline.total_bytes,
            baseline.charged_bytes,
            baseline.delegated_bytes
        ]
    );

    let child = Handle::new(1, 2);
    let grandchild = Handle::new(2, 1);
    assert_eq!(
        invoke(POOL_SPLIT, root_handle, [quota, 1, full_rights, 0]),
        [0, child.raw(), 0, 0]
    );
    assert_eq!(
        invoke(POOL_SPLIT, child, [PAGE_SIZE, 2, full_rights, 0]),
        [0, grandchild.raw(), 0, 0]
    );
    assert_eq!(
        invoke(POOL_MERGE, root_handle, [child.raw(), 0, 0, 0]),
        reply(StatusCode::BUSY)
    );
    assert_eq!(
        invoke(POOL_MERGE, root_handle, [grandchild.raw(), 0, 0, 0]),
        reply(StatusCode::INVALID_ARGUMENT)
    );
    let space_kind = ObjectType::Space as u64;
    let [status, _, _, pool_incarnation] = invoke(OBJ_INFO, child, [0; 4]);
    assert_eq!(status, 0);
    assert_eq!(
        invoke(OBJ_CREATE, grandchild, [space_kind, 3, query, 0]),
        reply(StatusCode::OUT_OF_POOL)
    );
    assert_eq!(invoke(OBJ_CLOSE, grandchild, [0; 4]), [0; 4]);

    let created = Handle::new(3, 1);
    assert_eq!(
        invoke(OBJ_CREATE, child, [space_kind, 3, query, 0]),
        [0, created.raw(), 0, 0]
    );
    let [status, kind, rights, first_incarnation] = invoke(OBJ_INFO, created, [0; 4]);
    assert_eq!([status, kind, rights], [0, space_kind, query]);
    assert_ne!(first_incarnation, pool_incarnation);
    assert_eq!(
        invoke(POOL_USAGE, created, [0; 4]),
        reply(StatusCode::WRONG_TYPE)
    );
    assert_eq!(invoke(POOL_USAGE, child, [0; 4]), [0, quota, quota, 0]);
    assert_eq!(
        invoke(POOL_MERGE, root_handle, [child.raw(), 0, 0, 0]),
        reply(StatusCode::BUSY)
    );
    assert_eq!(invoke(OBJ_CLOSE, created, [0; 4]), [0; 4]);
    assert_eq!(
        invoke(OBJ_INFO, created, [0; 4]),
        reply(StatusCode::INVALID_HANDLE)
    );
    let replacement = Handle::new(3, 2);
    assert_eq!(
        invoke(OBJ_CREATE, child, [space_kind, 3, query, 0]),
        [0, replacement.raw(), 0, 0]
    );
    let [status, kind, rights, second_incarnation] = invoke(OBJ_INFO, replacement, [0; 4]);
    assert_eq!([status, kind, rights], [0, space_kind, query]);
    assert!(second_incarnation > first_incarnation);
    assert_eq!(invoke(CAP_DROP, replacement, [0; 4]), [0; 4]);

    cspace_calls(&mut invoke, child, quota);

    assert_eq!(
        invoke(POOL_MERGE, root_handle, [child.raw(), 0, 0, 0]),
        [0; 4]
    );
    assert_eq!(
        invoke(POOL_USAGE, child, [0; 4]),
        reply(StatusCode::PEER_CLOSED)
    );
    assert_eq!(invoke(OBJ_CLOSE, child, [0; 4]), [0; 4]);
    assert_eq!(
        invoke(POOL_USAGE, root_handle, [0; 4]),
        [
            0,
            baseline.total_bytes,
            baseline.charged_bytes,
            baseline.delegated_bytes
        ]
    );

    cap_move_calls(&mut invoke, root_handle);

    assert_eq!(
        code.with_primary(context, || call(
            POOL_USAGE,
            root_handle.raw(),
            [0; 4],
            false
        ))
        .unwrap(),
        reply(StatusCode::INVALID_HANDLE)
    );
    objects.destroy(context);
    assert_eq!(frames.root_usage(context), initial);
}

fn mapping_calls<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    code: &AddressSpace<'a, 'ipl>,
    region: &RegionRef<'a, 'ipl>,
) {
    let initial = frames.root_usage(context);
    let (mut objects, root) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 5, 5).unwrap();
    let read_execute = Rights::READ | Rights::EXEC;
    let region_handle = objects
        .access()
        .install_region(3, region.try_clone().unwrap(), read_execute | Rights::QUERY)
        .ok()
        .unwrap();
    let limited = objects
        .access()
        .install_region(4, region.try_clone().unwrap(), Rights::READ)
        .ok()
        .unwrap();
    let mut invoke = |selector, handle: Handle, args| {
        syscall::with_user_objects(context, code, &mut objects, || {
            call(selector, handle.raw(), args, false)
        })
        .unwrap()
    };
    let rights = u64::from((Rights::MANAGE | Rights::QUERY).bits());
    let space_type = ObjectType::Space as u64;
    let map_rights = u64::from(read_execute.bits());
    let reply = |status: StatusCode| [u64::from(status.raw()), 0, 0, 0];
    assert_eq!(
        invoke(REGION_INFO, limited, [0; 4]),
        reply(StatusCode::MISSING_RIGHT)
    );
    assert_eq!(
        invoke(REGION_LOAD, limited, [CODE_BASE, 1, 0, 0]),
        reply(StatusCode::MISSING_RIGHT)
    );
    assert_eq!(
        invoke(REGION_MERGE, region_handle, [limited.raw(), 0, 0, 0]),
        reply(StatusCode::MISSING_RIGHT)
    );
    assert_eq!(invoke(OBJ_CLOSE, limited, [0; 4]), [0; 4]);
    let first = Handle::new(1, 1);
    let second = Handle::new(2, 1);
    for space in [first, second] {
        assert_eq!(
            invoke(
                OBJ_CREATE,
                root,
                [space_type, u64::from(space.index()), rights, 0]
            ),
            [0, space.raw(), 0, 0]
        );
    }
    let budget = Handle::new(4, 2);
    let cpu = u64::from(crate::hal::zarch::cpu::inventory::CPUS.bsp_id().get());
    let budget_kind = ObjectType::Budget as u64;
    let budget_args = [cpu, 1000, 2000, 255];
    assert_eq!(
        invoke(OBJ_CREATE, root, [budget_kind, 4, rights, 1]),
        reply(StatusCode::INVALID_ARGUMENT)
    );
    assert_eq!(
        invoke(OBJ_CREATE, root, [budget_kind, 4, rights, 0]),
        [0, budget.raw(), 0, 0]
    );
    let info = invoke(OBJ_INFO, budget, [0; 4]);
    assert_eq!(info[..3], [0, budget_kind, rights]);
    assert_eq!(
        invoke(BUDGET_CONFIG, budget, [u64::MAX, 1000, 2000, 255]),
        reply(StatusCode::INVALID_ARGUMENT)
    );
    assert_eq!(
        invoke(BUDGET_CONFIG, budget, [cpu, 2000, 1000, 255]),
        reply(StatusCode::INVALID_ARGUMENT)
    );
    assert_eq!(
        invoke(BUDGET_CONFIG, budget, [cpu, 1000, 2000, 256]),
        reply(StatusCode::INVALID_ARGUMENT)
    );
    assert_eq!(invoke(BUDGET_CONFIG, budget, budget_args), [0; 4]);
    assert_eq!(
        invoke(BUDGET_CONFIG, budget, budget_args),
        reply(StatusCode::BUSY)
    );
    assert_eq!(invoke(OBJ_CLOSE, budget, [0; 4]), [0; 4]);
    assert_eq!(
        invoke(BUDGET_CONFIG, budget, budget_args),
        reply(StatusCode::INVALID_HANDLE)
    );

    let address = 0x0020_0000;
    let map = [address, region_handle.raw(), 0, map_rights];
    assert_eq!(
        invoke(
            SPACE_MAP,
            first,
            [address, region_handle.raw(), PAGE_SIZE, map_rights]
        ),
        reply(StatusCode::INVALID_ADDRESS)
    );
    assert_eq!(
        invoke(
            SPACE_MAP,
            first,
            [
                address,
                region_handle.raw(),
                0,
                u64::from((Rights::READ | Rights::WRITE).bits())
            ]
        ),
        reply(StatusCode::MISSING_RIGHT)
    );
    assert_eq!(invoke(SPACE_MAP, first, map), [0; 4]);
    assert_eq!(
        invoke(SPACE_MAP, first, map),
        reply(StatusCode::ADDRESS_CONFLICT)
    );
    assert_eq!(invoke(SPACE_MAP, second, map), [0; 4]);
    assert_eq!(
        invoke(
            SPACE_PROTECT,
            second,
            [
                address,
                region_handle.raw(),
                u64::from((Rights::READ | Rights::WRITE).bits()),
                0
            ]
        ),
        reply(StatusCode::MISSING_RIGHT)
    );
    assert_eq!(invoke(OBJ_CLOSE, region_handle, [0; 4]), [0; 4]);
    assert_eq!(
        invoke(OBJ_INFO, region_handle, [0; 4]),
        reply(StatusCode::INVALID_HANDLE)
    );
    assert_eq!(invoke(OBJ_CLOSE, first, [0; 4]), [0; 4]);
    assert_eq!(
        invoke(SPACE_QUERY, second, [address + 5, 0, 0, 0]),
        [0, address, PAGE_SIZE, map_rights]
    );
    assert_eq!(
        invoke(SPACE_UNMAP, second, [address + 5, 0, 0, 0]),
        reply(StatusCode::INVALID_ADDRESS)
    );
    assert_eq!(invoke(SPACE_UNMAP, second, [address, 0, 0, 0]), [0; 4]);
    assert_eq!(
        invoke(SPACE_QUERY, second, [address, 0, 0, 0]),
        reply(StatusCode::INVALID_ADDRESS)
    );
    assert_eq!(invoke(OBJ_CLOSE, second, [0; 4]), [0; 4]);
    objects.destroy(context);
    assert_eq!(frames.root_usage(context), initial);
}

fn region_calls<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    code: &AddressSpace<'a, 'ipl>,
    data: Region,
) {
    let physical = data.physical();
    let page = (crate::mm::hhdm::KERNEL_VIRTUAL_OFFSET + physical.start().get()) as *const u8;
    let initial = frames.root_usage(context);
    let pool = frames.root_pool();
    let (mut objects, root) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 5, 5).unwrap();
    let rights =
        Rights::MANAGE | Rights::READ | Rights::WRITE | Rights::EXEC | Rights::QUERY | Rights::DUP;
    let lower = objects
        .access()
        .install_region(1, data.share(context, &pool).unwrap(), rights)
        .ok()
        .unwrap();
    let mut invoke = |selector, handle: Handle, args| {
        syscall::with_user_objects(context, code, &mut objects, || {
            call(selector, handle.raw(), args, false)
        })
        .unwrap()
    };
    let reply = |status: StatusCode| [u64::from(status.raw()), 0, 0, 0];
    assert_eq!(
        invoke(REGION_INFO, lower, [0; 4]),
        [0, 2 * PAGE_SIZE, PAGE_SIZE, 0]
    );
    assert_eq!(
        invoke(REGION_INFO, lower, [0, 0, 0, 1]),
        reply(StatusCode::INVALID_ARGUMENT)
    );
    assert_eq!(
        invoke(REGION_INFO, root, [0; 4]),
        reply(StatusCode::WRONG_TYPE)
    );
    let original = invoke(OBJ_INFO, lower, [0; 4]);
    assert_eq!(
        original[..3],
        [0, ObjectType::Region as u64, u64::from(rights.bits())]
    );
    assert_eq!(
        invoke(REGION_SPLIT, lower, [1, 2, root.raw(), 0]),
        reply(StatusCode::INVALID_ARGUMENT)
    );

    let small_pool = Handle::new(4, 1);
    assert_eq!(
        invoke(
            POOL_SPLIT,
            root,
            [PAGE_SIZE - 1, 4, u64::from(Rights::MANAGE.bits()), 0]
        ),
        [0, small_pool.raw(), 0, 0]
    );
    assert_eq!(
        invoke(REGION_SPLIT, lower, [PAGE_SIZE, 2, small_pool.raw(), 0]),
        reply(StatusCode::OUT_OF_POOL)
    );
    assert_eq!(
        invoke(REGION_ZERO, lower, [0; 4]),
        reply(StatusCode::UNSUPPORTED)
    );
    let before_split = invoke(POOL_USAGE, root, [0; 4]);
    let upper = Handle::new(2, 1);
    assert_eq!(
        invoke(REGION_SPLIT, lower, [PAGE_SIZE, 2, root.raw(), 0]),
        [0, upper.raw(), 0, 0]
    );
    assert_eq!(
        invoke(REGION_MERGE, lower, [lower.raw(), 0, 0, 0]),
        reply(StatusCode::INVALID_ARGUMENT)
    );
    assert_eq!(
        invoke(REGION_MERGE, upper, [lower.raw(), 0, 0, 0]),
        reply(StatusCode::INVALID_ARGUMENT)
    );
    assert_eq!(
        invoke(REGION_MERGE, lower, [root.raw(), 0, 0, 0]),
        reply(StatusCode::WRONG_TYPE)
    );
    assert_eq!(invoke(REGION_MERGE, lower, [upper.raw(), 0, 0, 0]), [0; 4]);
    assert_eq!(
        invoke(REGION_INFO, upper, [0; 4]),
        reply(StatusCode::INVALID_HANDLE)
    );
    assert_eq!(
        invoke(REGION_INFO, lower, [0; 4]),
        [0, 2 * PAGE_SIZE, PAGE_SIZE, 0]
    );
    assert_eq!(invoke(POOL_USAGE, root, [0; 4]), before_split);
    let upper = Handle::new(2, 2);
    assert_eq!(
        invoke(REGION_SPLIT, lower, [PAGE_SIZE, 2, root.raw(), 0]),
        [0, upper.raw(), 0, 0]
    );
    assert_eq!(invoke(OBJ_INFO, lower, [0; 4]), original);
    assert_ne!(invoke(OBJ_INFO, upper, [0; 4])[3], original[3]);
    for region in [lower, upper] {
        assert_eq!(
            invoke(REGION_INFO, region, [0; 4]),
            [0, PAGE_SIZE, PAGE_SIZE, 0]
        );
    }

    let space = Handle::new(3, 1);
    assert_eq!(
        invoke(
            OBJ_CREATE,
            root,
            [
                ObjectType::Space as u64,
                3,
                u64::from(Rights::MANAGE.bits()),
                0
            ]
        ),
        [0, space.raw(), 0, 0]
    );
    let address = 0x0020_0000;
    let mapping = [
        address,
        lower.raw(),
        0,
        u64::from((Rights::READ | Rights::EXEC).bits()),
    ];
    assert_eq!(
        invoke(SPACE_MAP, space, mapping),
        reply(StatusCode::NOT_QUIESCENT)
    );
    for length in [0, PAGE_SIZE + 1] {
        assert_eq!(
            invoke(REGION_LOAD, lower, [CODE_BASE, length, 0, 0]),
            reply(StatusCode::INVALID_ARGUMENT)
        );
    }
    let crossing = CODE_BASE + PAGE_SIZE - 1;
    assert_eq!(
        invoke(REGION_LOAD, lower, [crossing, 2, 0, 0]),
        reply(StatusCode::FAULT)
    );
    assert_eq!(
        invoke(SPACE_MAP, space, mapping),
        reply(StatusCode::NOT_QUIESCENT)
    );

    let code_start = &raw const ipl_user_start;
    let code_len = (&raw const ipl_user_end).addr() - code_start.addr();
    let expected = unsafe { slice::from_raw_parts(code_start, code_len) };
    let load = [CODE_BASE, code_len as u64, 0, 0];
    assert_eq!(invoke(REGION_LOAD, lower, load), [0; 4]);
    assert_eq!(
        invoke(REGION_LOAD, lower, [crossing, 2, 0, 0]),
        reply(StatusCode::FAULT)
    );
    // The fixture still owns the original physical extent. The completed
    // calls leave the direct alias readable and no other CPU can modify it.
    let bytes = unsafe { slice::from_raw_parts(page, PAGE_SIZE as usize) };
    assert_eq!(&bytes[..code_len], expected);
    assert!(bytes[code_len..].iter().all(|&byte| byte == 0));

    assert_eq!(invoke(SPACE_MAP, space, mapping), [0; 4]);
    assert_eq!(invoke(REGION_LOAD, lower, load), reply(StatusCode::BUSY));
    assert_eq!(invoke(REGION_ZERO, lower, [0; 4]), reply(StatusCode::BUSY));
    assert_eq!(
        invoke(REGION_MERGE, lower, [upper.raw(), 0, 0, 0]),
        reply(StatusCode::BUSY)
    );
    assert_eq!(
        invoke(REGION_INFO, upper, [0; 4]),
        [0, PAGE_SIZE, PAGE_SIZE, 0]
    );
    let rx = u64::from((Rights::READ | Rights::EXEC).bits());
    let rw = u64::from((Rights::READ | Rights::WRITE).bits());
    assert_eq!(
        invoke(SPACE_PROTECT, space, [address, upper.raw(), rx, 0]),
        reply(StatusCode::INVALID_ARGUMENT)
    );
    assert_eq!(
        invoke(SPACE_PROTECT, space, [address, lower.raw(), rx, 0]),
        [0; 4]
    );
    assert_eq!(
        invoke(SPACE_PROTECT, space, [address, lower.raw(), rw, 0]),
        [0; 4]
    );
    assert_eq!(
        invoke(SPACE_PROTECT, space, [address, lower.raw(), rx, 0]),
        [0; 4]
    );
    assert_eq!(invoke(REGION_LOAD, upper, load), [0; 4]);
    let upper_incarnation = invoke(OBJ_INFO, upper, [0; 4])[3];
    assert_eq!(
        invoke(SPACE_REPLACE, space, [address, upper.raw(), u64::MAX, rx]),
        reply(StatusCode::VALUE_CHANGED)
    );
    assert_eq!(
        invoke(SPACE_REPLACE, space, [address, upper.raw(), original[3], rx]),
        [0; 4]
    );
    assert_eq!(
        invoke(SPACE_REPLACE, space, [address, lower.raw(), upper_incarnation, rx]),
        [0; 4]
    );
    // Replace the mapping's authority with an independently derived grant.
    assert_eq!(invoke(OBJ_CLOSE, small_pool, [0; 4]), [0; 4]);
    let [status, derived, ..] = invoke(CAP_DUP, lower, [4, rx, 0, 0]);
    assert_eq!(status, 0);
    let derived = Handle::from_raw(derived);
    assert_eq!(
        invoke(SPACE_PROTECT, space, [address, derived.raw(), rx, 0]),
        [0; 4]
    );
    let before_close = invoke(POOL_USAGE, root, [0; 4]);
    assert_eq!(invoke(OBJ_CLOSE, lower, [0; 4]), [0; 4]);
    assert_eq!(invoke(OBJ_CLOSE, derived, [0; 4]), [0; 4]);
    assert_eq!(
        invoke(REGION_INFO, lower, [0; 4]),
        reply(StatusCode::INVALID_HANDLE)
    );
    assert_eq!(invoke(POOL_USAGE, root, [0; 4]), before_close);
    assert_eq!(invoke(SPACE_UNMAP, space, [address, 0, 0, 0]), [0; 4]);
    let after_unmap = invoke(POOL_USAGE, root, [0; 4]);
    // The leaf table, three upper tables, the Region, lineage and mapping slab.
    assert_eq!(
        before_close[2] - after_unmap[2],
        PRIVATE_PAGE_TABLE_CHARGE + 15 * PAGE_SIZE
    );
    objects.destroy(context);
    assert_eq!(frames.root_usage(context), initial);
}

fn cspace_calls(
    invoke: &mut impl FnMut(u64, Handle, [u64; 4]) -> [u64; 4],
    pool: Handle,
    quota: u64,
) {
    const MAX_SLOTS: u32 = 4096;
    let kind = ObjectType::CSpace as u64;
    let query = u64::from(Rights::QUERY.bits());
    let both = u64::from((Rights::MANAGE | Rights::QUERY).bits());
    let reply = |status: StatusCode| [u64::from(status.raw()), 0, 0, 0];
    let read_only = Handle::new(3, 3);
    let writable = Handle::new(3, 4);
    let size = CSpaceSize {
        initial: 0,
        maximum: MAX_SLOTS,
    };
    let invalid_size = CSpaceSize {
        initial: MAX_SLOTS + 1,
        ..size
    };

    // OBJ-5. The destination remains vacant if the initial count is invalid.
    assert_eq!(
        invoke(OBJ_CREATE, pool, [kind, 3, both, invalid_size.raw()]),
        reply(StatusCode::LIMIT_EXCEEDED)
    );
    assert_eq!(
        invoke(OBJ_CREATE, pool, [kind, 3, query, size.raw()]),
        [0, read_only.raw(), 0, 0]
    );
    assert_eq!(
        invoke(CSPACE_GROW, read_only, [1, 0, 0, 0]),
        reply(StatusCode::MISSING_RIGHT)
    );
    assert_eq!(invoke(OBJ_CLOSE, read_only, [0; 4]), [0; 4]);

    assert_eq!(
        invoke(OBJ_CREATE, pool, [kind, 3, both, size.raw()]),
        [0, writable.raw(), 0, 0]
    );
    let [status, object_type, rights, incarnation] = invoke(OBJ_INFO, writable, [0; 4]);
    assert_eq!([status, object_type, rights], [0, kind, both]);
    assert_eq!(
        invoke(CSPACE_GROW, writable, [u64::from(MAX_SLOTS) + 1, 0, 0, 0]),
        reply(StatusCode::LIMIT_EXCEEDED)
    );
    let before_growth = invoke(POOL_USAGE, pool, [0; 4]);
    assert_eq!(before_growth[0], 0);
    assert_eq!(
        invoke(CSPACE_GROW, writable, [u64::from(MAX_SLOTS), 0, 0, 0]),
        reply(StatusCode::OUT_OF_POOL)
    );
    assert_eq!(invoke(POOL_USAGE, pool, [0; 4]), before_growth);
    assert_eq!(invoke(CSPACE_GROW, writable, [1, 0, 0, 0]), [0; 4]);
    let after_growth = invoke(POOL_USAGE, pool, [0; 4]);
    assert_eq!(after_growth, [0, quota, before_growth[2] + PAGE_SIZE, 0]);
    assert_eq!(invoke(CSPACE_GROW, writable, [1, 0, 0, 0]), [0; 4]);
    assert_eq!(invoke(POOL_USAGE, pool, [0; 4]), after_growth);
    assert_eq!(
        invoke(CSPACE_GROW, writable, [0; 4]),
        reply(StatusCode::INVALID_ARGUMENT)
    );
    assert_eq!(
        invoke(OBJ_INFO, writable, [0; 4]),
        [0, kind, both, incarnation]
    );
    assert_eq!(invoke(OBJ_CLOSE, writable, [0; 4]), [0; 4]);
    assert_eq!(invoke(POOL_USAGE, pool, [0; 4]), [0, quota, 0, 0]);
}

fn cap_move_calls(invoke: &mut impl FnMut(u64, Handle, [u64; 4]) -> [u64; 4], root: Handle) {
    let kind = ObjectType::CSpace as u64;
    let manage = u64::from(Rights::MANAGE.bits());
    let query = u64::from(Rights::QUERY.bits());
    let size = CSpaceSize {
        initial: 2,
        maximum: 2,
    }
    .raw();
    let reply = |status: StatusCode| [u64::from(status.raw()), 0, 0, 0];
    let usage = invoke(POOL_USAGE, root, [0; 4]);
    assert_eq!(usage[0], 0);

    let first = Handle::new(2, 2);
    let second = Handle::new(3, 5);
    assert_eq!(
        invoke(OBJ_CREATE, root, [kind, 2, query, size]),
        [0, first.raw(), 0, 0]
    );
    assert_eq!(
        invoke(OBJ_CREATE, root, [kind, 3, manage, size]),
        [0, second.raw(), 0, 0]
    );
    assert_eq!(
        invoke(CAP_MOVE, root, [0, first.raw(), 0, 0]),
        reply(StatusCode::MISSING_RIGHT)
    );
    assert_eq!(
        invoke(CAP_MOVE, second, [0, second.raw(), 0, 0]),
        reply(StatusCode::INVALID_ARGUMENT)
    );
    assert_eq!(invoke(OBJ_CLOSE, first, [0; 4]), [0; 4]);
    let first = Handle::new(2, 3);
    assert_eq!(
        invoke(OBJ_CREATE, root, [kind, 2, manage, size]),
        [0, first.raw(), 0, 0]
    );

    let pool = Handle::new(1, 3);
    assert_eq!(
        invoke(POOL_SPLIT, root, [PAGE_SIZE, 1, query, 0]),
        [0, pool.raw(), 0, 0]
    );
    let pool_info = invoke(OBJ_INFO, pool, [0; 4]);
    assert_eq!(pool_info[0], 0);
    assert_eq!(
        invoke(CAP_MOVE, pool, [0, first.raw(), 2, 0]),
        reply(StatusCode::INVALID_HANDLE)
    );
    assert_eq!(invoke(OBJ_INFO, pool, [0; 4]), pool_info);

    let slot0 = Handle::new(0, 1);
    assert_eq!(
        invoke(CAP_MOVE, pool, [0, first.raw(), 0, 0]),
        [0, slot0.raw(), 0, 0]
    );
    assert_eq!(
        invoke(OBJ_INFO, pool, [0; 4]),
        reply(StatusCode::INVALID_HANDLE)
    );
    assert_eq!(
        invoke(CAP_MOVE, slot0, [first.raw(), second.raw(), 0, 0]),
        [0, slot0.raw(), 0, 0]
    );
    assert_eq!(
        invoke(CAP_MOVE, slot0, [first.raw(), 0, 1, 0]),
        reply(StatusCode::INVALID_HANDLE)
    );
    let slot1 = Handle::new(1, 1);
    assert_eq!(
        invoke(CAP_MOVE, slot0, [second.raw(), second.raw(), 1, 0]),
        [0, slot1.raw(), 0, 0]
    );
    assert_eq!(
        invoke(CAP_MOVE, slot1, [second.raw(), 0, 0, 0]),
        reply(StatusCode::BUSY)
    );
    let returned = Handle::new(1, 4);
    assert_eq!(
        invoke(CAP_MOVE, slot1, [second.raw(), 0, 1, 0]),
        [0, returned.raw(), 0, 0]
    );
    assert_eq!(invoke(OBJ_INFO, returned, [0; 4]), pool_info);
    assert_eq!(invoke(CAP_DROP, returned, [0; 4]), [0; 4]);

    // Close the outer CSpace with both a CSpace and a Pool still inside.
    let owned = Handle::new(1, 5);
    assert_eq!(
        invoke(POOL_SPLIT, root, [PAGE_SIZE, 1, query, 0]),
        [0, owned.raw(), 0, 0]
    );
    let slot0 = Handle::new(0, 2);
    assert_eq!(
        invoke(CAP_MOVE, owned, [0, first.raw(), 0, 0]),
        [0, slot0.raw(), 0, 0]
    );
    assert_eq!(
        invoke(CAP_MOVE, first, [0, second.raw(), 0, 0]),
        [0, slot0.raw(), 0, 0]
    );
    assert_eq!(invoke(OBJ_CLOSE, second, [0; 4]), [0; 4]);
    assert_eq!(invoke(POOL_USAGE, root, [0; 4]), usage);

    let create = |invoke: &mut dyn FnMut(u64, Handle, [u64; 4]) -> [u64; 4], index| {
        let [status, raw, rest @ ..] = invoke(OBJ_CREATE, root, [kind, index, manage, size]);
        assert_eq!(status, 0);
        assert_eq!(rest, [0; 2]);
        Handle::from_raw(raw)
    };
    let mut nested = create(invoke, 1);
    for _ in 0..256 {
        let index = 3 - u64::from(nested.index());
        let outer = create(invoke, index);
        assert_eq!(
            invoke(CAP_MOVE, nested, [0, outer.raw(), 0, 0]),
            [0, Handle::new(0, 1).raw(), 0, 0]
        );
        nested = outer;
    }
    assert_eq!(invoke(OBJ_CLOSE, nested, [0; 4]), [0; 4]);
    assert_eq!(invoke(POOL_USAGE, root, [0; 4]), usage);
}

fn call(selector: u64, handle: u64, args: [u64; 4], other_svc: bool) -> [u64; 4] {
    let (entry, saved) = if other_svc {
        (
            &raw const ipl_user_svc_other,
            &raw const ipl_user_svc_other_saved,
        )
    } else {
        (
            &raw const ipl_user_svc_zero,
            &raw const ipl_user_svc_zero_saved,
        )
    };
    let mut initial = InterruptFrame {
        psw: ZPsw {
            mask: USER_PSW,
            address: code_address(entry),
        },
        gprs: core::array::from_fn(|index| 0x1020_3040_5060_7080 + index as u64),
        access_regs: core::array::from_fn(|index| 0x8000_0020 + index as u32),
    };
    initial.gprs[1] = selector;
    initial.gprs[2] = handle;
    initial.gprs[3..=6].copy_from_slice(&args);
    // R15 deliberately names no user mapping. Entry must use its kernel stack.
    let returned = enter(&initial, code_address(saved));
    assert_eq!(returned.psw.mask, initial.psw.mask);
    assert_eq!(returned.access_regs, initial.access_regs);
    assert_eq!(returned.gprs[..2], initial.gprs[..2]);
    assert_eq!(returned.gprs[6..], initial.gprs[6..]);
    [
        returned.gprs[2],
        returned.gprs[3],
        returned.gprs[4],
        returned.gprs[5],
    ]
}

/// Run a problem-state fixture with its primary address space installed.
pub(crate) fn run_program(entry: u64, gprs: [u64; 16], saved_address: u64) -> [u64; 16] {
    let initial = InterruptFrame {
        psw: ZPsw {
            mask: USER_PSW,
            address: entry,
        },
        gprs,
        access_regs: [0; 16],
    };
    enter(&initial, saved_address).gprs
}

fn enter(initial: &InterruptFrame, saved_address: u64) -> InterruptFrame {
    let mut run = Run {
        supervisor: SupervisorState {
            stack: 0,
            access_regs: [0; 16],
        },
        saved_address,
        returned: None,
    };
    let run_ptr = &raw mut run;
    assert!(
        RUN.compare_exchange(
            ptr::null_mut(),
            run_ptr,
            Ordering::Release,
            Ordering::Relaxed
        )
        .is_ok()
    );
    // The BSP owns this run, with external and I/O interrupts masked and
    // CR1 scoped to its RX test program. Assembly records the continuation
    // before loading the problem-state PSW.
    unsafe { ipl_enter_user(initial, &raw mut (*run_ptr).supervisor) };

    let returned = run.returned.unwrap();
    assert!(RUN.load(Ordering::Relaxed).is_null());
    returned
}

pub(super) fn complete(frame: &mut InterruptFrame, code: u16) -> bool {
    if !frame.psw.mask.problem_state() || code != fixup::OPERATION_EXCEPTION {
        return false;
    }
    // Only the BSP enters problem state in the IPL suite. Its Run lives on
    // the suspended BSP stack until the expected program interruption.
    let Some(run) = (unsafe { RUN.load(Ordering::Acquire).as_mut() }) else {
        return false;
    };
    if frame.psw.address != run.saved_address {
        return false;
    }
    RUN.store(ptr::null_mut(), Ordering::Relaxed);
    run.returned = Some(*frame);
    frame.psw = ZPsw {
        mask: PswMask::KERNEL_DAT,
        address: ipl_return_from_user as *const () as u64,
    };
    frame.gprs[15] = run.supervisor.stack;
    frame.access_regs = run.supervisor.access_regs;
    true
}

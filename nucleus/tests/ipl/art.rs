// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    hal::zarch::cpu::{
        art::ArtContext,
        clock::{TodTicks, timer::DispatchTimer},
        dat::Granule,
        user::{Context, Event},
    },
    mm::{
        boot::PAGE_SIZE,
        dat::{AddressSpace, Dat, Permissions, Root},
        frames::FrameAllocator,
        region::{RegionRef, RootRegions},
    },
    sync::KernelContext,
    sys::{
        logging::log,
        objects::{ObjectSpace, PublishedThread},
        syscall,
    },
};
use affine_uf::{
    address::VirtAddr, fault::Class, object::Rights, status::StatusCode, syscall::THREAD_EXIT,
};
use affine_messages::{Diagnostic, Record, ids};
use core::{arch::global_asm, slice};

const ENTRY: VirtAddr = VirtAddr::new(0x10_0000);
const PRIMARY_ALIAS: VirtAddr = VirtAddr::new(0x20_0000);
const INITIAL: u64 = 0x0123_4567_89ab_cdef;
const UPDATED: u64 = 0xfedc_ba98_7654_3210;
const PROBE_SLICE: TodTicks = const { TodTicks::from_ns_ceil(100_000_000).unwrap() };

unsafe extern "C" {
    static art_probe_start: u8;
    static art_probe_end: u8;
}

global_asm!(
    include_str!("art.S"),
    exit_selector = const THREAD_EXIT
);

#[repr(u16)]
enum Check {
    ReadWrite = 1,
    Unbound,
    Replaced,
    ReadOnly,
    Protection,
    Preserved,
}

fn check(stage: Check, event: Event, fault_code: Option<u16>) -> Result<(), Record> {
    match (event, fault_code) {
        (Event::Exit(0), None) => Ok(()),
        (Event::Fault(fault), Some(code))
            if fault.class == Class::Window && fault.interruption as u16 == code =>
        {
            Ok(())
        }
        (Event::Fault(fault), _) => Err(ids::AFNHLAR006W(stage as u16, fault.interruption as u16)),
        _ => Err(ids::AFNHLAR006W(stage as u16, 0)),
    }
}

fn probe<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    space: &AddressSpace<'a, 'ipl>,
    objects: &mut ObjectSpace<'a, 'ipl>,
    art: &mut ArtContext<'a, 'ipl>,
    thread: PublishedThread,
    operands: [u64; 3],
    ticks: TodTicks,
) -> Result<Event, Record> {
    let [alet, expected, replacement] = operands;
    let mut registers = Context::new(
        ENTRY,
        VirtAddr::new(0),
        [alet, PRIMARY_ALIAS.get(), expected, 0, replacement],
    );
    let art = core::ptr::from_mut(art);
    let (slice, _) = DispatchTimer::measure(context.cpu(), ticks, |timer| {
        syscall::with_user_art(context, space, None, objects, art, Some(thread), || unsafe {
            Context::run_raw(&raw mut registers, timer, art, None)
        })
        .map_err(|error| error.record())?
        .expect("UNCONTENDED IPL TEST SPACE")
        .map_err(|error| error.record())
    })
    .map_err(|error| error.record())?;
    let slice = slice?;
    Ok(slice.event)
}

fn setup_error(status: StatusCode) -> Record {
    ids::AFNHLAR005W(status.raw())
}

fn exercise_window<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    region: &RegionRef<'a, 'ipl>,
) -> Result<(), Record> {
    let pool = frames.root_pool();
    let mut space = dat
        .new_space_owner(&pool, context, Root::Segment)
        .map_err(|error| error.record())?;
    let result = (|| {
        let start = &raw const art_probe_start;
        let end = &raw const art_probe_end;
        // These symbols delimit one contiguous position-independent program.
        let code = unsafe { slice::from_raw_parts(start, end.addr() - start.addr()) };
        let executable_space = space
            .exclusive()
            .ok_or_else(|| setup_error(StatusCode::INTERNAL_FAILURE))?;
        let mut executable = dat
            .allocate(frames, context, Granule::Page)
            .map_err(|error| error.record())?;
        if let Err(error) = executable.write(0, code) {
            executable.release(context);
            return Err(error.record());
        }
        if let Err((error, executable)) =
            executable_space.map(context, ENTRY, executable, Permissions::ReadExecute)
        {
            executable.release(context);
            return Err(error.record());
        }
        let scratch = dat
            .allocate(frames, context, Granule::Page)
            .map_err(|error| error.record())?;
        if let Err((error, scratch)) = space
            .exclusive()
            .ok_or_else(|| setup_error(StatusCode::INTERNAL_FAILURE))?
            .map(context, PRIMARY_ALIAS, scratch, Permissions::ReadWrite)
        {
            scratch.release(context);
            return Err(error.record());
        }

        let (mut objects, funding) =
            ObjectSpace::bootstrap(context, frames.root_pool(), dat, 3, 3).map_err(setup_error)?;
        let result = (|| {
            let thread = objects
                .access()
                .create_thread(context, funding, 1, Rights::MANAGE)
                .map_err(setup_error)?;
            let identity = objects
                .access()
                .take_scheduler_identity(context, thread)
                .map_err(setup_error)?;
            let result = (|| {
                let target = PublishedThread::from_ref(&identity);
                let rights = Rights::READ | Rights::WRITE | Rights::WINDOW;
                let copy = region.try_clone().map_err(|error| error.record())?;
                let region_cap = match objects.access().install_region(2, copy, rights) {
                    Ok(cap) => cap,
                    Err((status, copy)) => {
                        copy.release(context, |_, _| {});
                        return Err(setup_error(status));
                    }
                };
                let mut art =
                    ArtContext::allocate(context, &pool, dat).map_err(|error| error.record())?;
                let result = (|| {
                    let space = space.reference().get();
                    let writable = objects
                        .access()
                        .window_bind(
                            context, &mut art, target, region_cap, 0, 0, PAGE_SIZE, rights,
                        )
                        .map_err(setup_error)?;
                    let event = probe(
                        context,
                        space,
                        &mut objects,
                        &mut art,
                        target,
                        [writable, INITIAL, UPDATED],
                        TodTicks(1),
                    )?;
                    assert_eq!(event, Event::SliceExpired);
                    let event = probe(
                        context,
                        space,
                        &mut objects,
                        &mut art,
                        target,
                        [writable, INITIAL, UPDATED],
                        PROBE_SLICE,
                    )?;
                    check(Check::ReadWrite, event, None)?;

                    art.unbind(context, 0).map_err(|error| error.record())?;
                    let event = probe(
                        context,
                        space,
                        &mut objects,
                        &mut art,
                        target,
                        [writable, UPDATED, 0],
                        PROBE_SLICE,
                    )?;
                    check(Check::Unbound, event, Some(0x29))?;

                    let readonly = objects
                        .access()
                        .window_bind(
                            context,
                            &mut art,
                            target,
                            region_cap,
                            0,
                            0,
                            PAGE_SIZE,
                            Rights::READ | Rights::WINDOW,
                        )
                        .map_err(setup_error)?;
                    let mut run =
                        |operands| probe(context, space, &mut objects, &mut art, target, operands, PROBE_SLICE);
                    check(Check::Replaced, run([writable, UPDATED, 0])?, Some(0x2a))?;
                    check(Check::ReadOnly, run([readonly, UPDATED, 0])?, None)?;
                    check(
                        Check::Protection,
                        run([readonly, UPDATED, INITIAL])?,
                        Some(4),
                    )?;
                    check(Check::Preserved, run([readonly, UPDATED, 0])?, None)
                })();
                unsafe { art.release(context) };
                result
            })();
            identity.release(context, |_, _| {});
            result
        })();
        objects.destroy(context);
        result
    })();
    space.close(context);
    result
}

pub(super) fn run<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    roots: &mut RootRegions<'_>,
) {
    let before = frames.root_usage(context);
    if let Err(record) = exercise(context, frames, dat, roots) {
        log!(record);
        panic!("ART WINDOW TEST FAILED");
    }
    assert_eq!(
        before,
        frames.root_usage(context),
        "ART TEST LEAKED POOL STORAGE"
    );
    log!(AFNHLAR004I);
}

fn exercise<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    roots: &mut RootRegions<'_>,
) -> Result<(), Record> {
    roots.with_test_page(|mut region| {
        if let Err(error) = dat.initialize_region_page(&mut region, &INITIAL.to_be_bytes()) {
            return (region, Err(error.record()));
        }
        let region = match region.share(context, &frames.root_pool()) {
            Ok(region) => region,
            Err((error, region)) => return (region, Err(error.record())),
        };
        let result = exercise_window(context, frames, dat, &region);
        let region = region
            .try_unwrap(context)
            .unwrap_or_else(|_| crate::sys::panic::terminate(Some(ids::AFNHLAR007E)));
        (region, result)
    })
}

// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

mod art;

use super::{
    budget::Budget,
    device::Device,
    logging::log,
    machine,
    objects::ObjectSpace,
    panic::terminate,
    root_image,
    scheduler::{DispatchResources, Scheduler},
    state,
};
use crate::{
    hal::zarch::{
        cpu::{
            clock::TimingFacilities,
            dat::Granule,
            interrupt,
            percpu::PerCpu,
            user::{Context, Event},
        },
        css,
        init::start::IplState,
    },
    libk::cmdline::{CMDLINE_EXECUTION_DEVELOPMENT, CMDLINE_POOL_RESERVE, CommandLine},
    mm::{
        boot::{BootAllocError, MAX_EXTENTS, PAGE_SIZE},
        dat::{AddressSpace, Dat, Permissions, Root, SpaceOwner},
        frames::FrameAllocator,
        region::RootRegions,
    },
    sync::KernelContext,
};
use affine_abi::{
    address::{PhysAddr, VirtAddr},
    bootstrap::{GRANT_BYTES, Grant, HEADER_BYTES, Header, MANIFEST_BYTES, MAX_GRANTS},
    object::{ObjectType, Rights},
    status::StatusCode,
};
use affine_messages::{Diagnostic, Record, ids};
use core::{mem::MaybeUninit, num::NonZeroUsize, str};

pub(crate) unsafe fn start(ipl: IplState<'static>) -> ! {
    let IplState {
        mut boot_memory,
        dat,
        bsp,
        command_line,
        protocol,
        linked_image,
    } = ipl;
    let hhdm = protocol.hhdm();
    let development = match command_line.value(CMDLINE_EXECUTION_DEVELOPMENT) {
        Ok(Some(b"on")) => true,
        Ok(None | Some(b"off")) => false,
        _ => terminate(Some(ids::AFNSYEX018E)),
    };
    root_image::check_development_mode(development)
        .unwrap_or_else(|error| terminate(Some(error.record())));
    let staged = unsafe { root_image::staged_bytes(protocol, linked_image) }
        .unwrap_or_else(|error| terminate(Some(error.record())));
    let staged = staged.map(|bytes| {
        root_image::StagedImage::authenticate(bytes)
            .unwrap_or_else(|error| terminate(Some(error.record())))
    });
    let verified = matches!(&staged, Some(root_image::StagedImage::Verified(_)));
    if verified {
        log!(AFNSYEX023I);
    }
    let root_image = staged.map(|staged| {
        let image = root_image::RootImage::parse(staged.elf())
            .unwrap_or_else(|error| terminate(Some(error.record())));
        log!(
            AFNSYEX006I,
            image.entry().get(),
            image.segments().count() as u16
        );
        let loaded = unsafe {
            image.load(
                &mut boot_memory,
                PhysAddr::new(hhdm.physical_coverage_end()),
            )
        }
        .unwrap_or_else(|error| terminate(Some(error.record())));
        #[cfg(feature = "ipl-tests")]
        unsafe {
            image.check_loaded(&loaded, hhdm);
        }
        log!(AFNSYEX007I, loaded.region.physical().byte_len());
        loaded
    });

    let dispatch_root = development || verified;
    machine::initialize(
        development,
        root_image.is_some(),
        dat.has_execute_protection(),
        verified,
    );
    let pages = pool_reserve(&command_line, boot_memory.layout().free_bytes())
        .unwrap_or_else(|record| terminate(Some(record)));
    let (frames, mut root_regions) = unsafe { FrameAllocator::from_boot(boot_memory, pages) }
        .unwrap_or_else(|error| {
            let record = match error {
                BootAllocError::Exhausted => ids::AFNMMBT010E(pages.get() as u64),
                _ => error.record(),
            };
            terminate(Some(record))
        });

    // The IPL CPU alone initializes these values. Thread ownership transfers
    // to APs retain references to them after the sender returns from SVC.
    static mut DAT: MaybeUninit<Dat> = MaybeUninit::uninit();
    static mut FRAMES: MaybeUninit<FrameAllocator<'static>> = MaybeUninit::uninit();
    let dat: &'static Dat = unsafe { (&mut *(&raw mut DAT)).write(dat) };
    let frames: &'static FrameAllocator<'static> =
        unsafe { (&mut *(&raw mut FRAMES)).write(frames) };

    unsafe {
        KernelContext::enter(bsp, |context| {
            css::initialize(context);
            let usage = frames.root_usage(context);
            log!(AFNMMBT011I, usage.total_bytes, root_regions.byte_len());
            if dat.has_execute_protection() {
                match art::qualify(context, frames, dat, &mut root_regions) {
                    Ok(()) => {
                        machine::publish_art();
                        log!(AFNHLAR004I);
                    }
                    Err(record) => log!(record),
                }
            }
            #[cfg(feature = "ipl-tests")]
            crate::hal::zarch::cpu::irq::with_external_enabled(|| {
                crate::ipl_tests::run(
                    context,
                    frames,
                    dat,
                    &mut root_regions,
                    root_image.is_some(),
                );
            });
            #[cfg(feature = "ipl-tests")]
            crate::ipl_tests::finish();
            state::finish_initialization();
            if let Some(image) = root_image.filter(|_| dispatch_root) {
                if dat.has_execute_protection() {
                    let mut scheduler =
                        Scheduler::on_cpu(bsp.logical_id, DispatchResources { frames });
                    let thread = start_initial_thread(
                        context,
                        frames,
                        dat,
                        root_regions,
                        &mut scheduler,
                        |context, space| image.map(context, dat, frames, space),
                    )
                    .unwrap_or_else(|record| terminate(Some(record)));
                    if development {
                        log!(AFNSYEX019W);
                    }
                    log!(AFNSYEX015I, thread);
                    dispatch(context, scheduler);
                } else {
                    log!(AFNSYEX012E);
                }
            }
        });
    }
    interrupt::wait_for_external_call()
}

pub(crate) fn secondary(cpu: &'static PerCpu) -> ! {
    unsafe {
        KernelContext::enter(cpu, |context| {
            let resources = cpu.scheduler_inbox.await_resources(context);
            dispatch(context, Scheduler::on_cpu(cpu.logical_id, resources))
        })
    }
}

fn dispatch(context: &mut KernelContext<'_>, mut scheduler: Scheduler<'static, 'static>) -> ! {
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    loop {
        let dispatch = scheduler
            .step(context, &timing)
            .unwrap_or_else(|error| terminate(Some(error.record())));
        let Some(dispatch) = dispatch else {
            scheduler.wait_idle(context);
            continue;
        };
        match dispatch.event {
            Event::Exit(value) => log!(AFNSYEX016I, dispatch.thread, value),
            Event::Fault(fault) if dispatch.fault_status != Some(StatusCode::WOULD_BLOCK) => {
                log!(
                    AFNSYEX017E,
                    dispatch.thread,
                    fault.interruption,
                    fault.saved_address
                );
            }
            _ => {}
        }
    }
}

pub(crate) fn start_initial_thread<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    roots: RootRegions<'ipl>,
    scheduler: &mut Scheduler<'a, 'ipl>,
    map_image: impl FnOnce(
        &mut KernelContext<'_>,
        &mut AddressSpace<'a, 'ipl>,
    ) -> Result<(VirtAddr, VirtAddr, VirtAddr), Record>,
) -> Result<u64, Record> {
    const PRIORITY: u8 = 128;
    const QUOTA_NS: u64 = 8_000_000;
    const PERIOD_NS: u64 = 10_000_000;
    const VACANT_SLOTS: u32 = 64;
    const _: () = assert!(MAX_EXTENTS + 2 <= MAX_GRANTS && MANIFEST_BYTES as u64 == PAGE_SIZE);
    let cpu = context.cpu().logical_id;
    let pool = frames.root_pool();
    let mut owner = Some(
        dat.new_space_owner(&pool, context, Root::RegionFirst)
            .map_err(|error| error.record())?,
    );
    let mut objects = None;
    let mut space = None;
    let mut root_thread = None;
    let prepare = (|| {
        let table = owner
            .as_mut()
            .and_then(SpaceOwner::exclusive)
            .ok_or(ids::AFNSYEX008E)?;
        let (entry, stack, manifest_address) = map_image(context, table)?;
        let count = roots.ranges().len() as u32;
        // Put the Space authority after the existing free slots so older
        // root images can keep allocating immediately after the Regions.
        let root_space_slot = count + 1 + VACANT_SLOTS;
        let first_device_slot = root_space_slot + 2;
        let slots = MAX_GRANTS as u32 + VACANT_SLOTS + 1;
        let (cspace, funding) = ObjectSpace::bootstrap(
            context,
            frames.root_pool(),
            dat,
            first_device_slot,
            slots,
        )
        .map_err(|status| ids::AFNSYEX013E(status.raw()))?;
        let cspace = objects.insert(cspace);
        root_thread = Some(
            cspace
                .access()
                .create_thread(
                    context,
                    funding,
                    root_space_slot + 1,
                    Rights::MANAGE | Rights::QUERY,
                )
                .map_err(|status| ids::AFNSYEX013E(status.raw()))?,
        );
        let mut grants = heapless::Vec::<Grant, MAX_GRANTS>::new();
        grants
            .push(Grant::new(ObjectType::Pool, funding))
            .map_err(|_| ids::AFNSYEX021E)?;
        let rights = Rights::QUERY
            | Rights::MANAGE
            | Rights::READ
            | Rights::WRITE
            | Rights::EXEC
            | Rights::DUP
            | Rights::REVOKE
            | Rights::WINDOW;
        for (index, region) in (1..=count).zip(roots) {
            let region = region
                .share(context, &pool)
                .map_err(|(error, _)| error.record())?;
            let handle = cspace
                .access()
                .install_region(index, region, rights)
                .map_err(|(status, region)| {
                    region.release(context, |_, _| {});
                    ids::AFNSYEX013E(status.raw())
                })?;
            grants
                .push(Grant::new(ObjectType::Region, handle))
                .map_err(|_| ids::AFNSYEX021E)?;
        }
        let incarnation = pool
            .new_incarnation(context)
            .map_err(|error| error.record())?;
        let root_space = cspace
            .access()
            .install_boot_space(
                context,
                root_space_slot,
                owner.take().ok_or(ids::AFNSYEX008E)?,
                incarnation,
            )
            .map_err(|status| ids::AFNSYEX013E(status.raw()))?;
        grants
            .push(Grant::new(ObjectType::Space, root_space))
            .map_err(|_| ids::AFNSYEX021E)?;
        let mut access = cspace.access();
        let mut devices = 0;
        let mut install_error = None;
        css::discover(context, |context, info| {
            let result = (|| {
                if grants.is_full() {
                    return Err(ids::AFNHLIO003E);
                }
                let index = first_device_slot + devices;
                access.grow_boot_slots(context, index + 1)
                    .map_err(|status| ids::AFNSYEX013E(status.raw()))?;
                let device = Device::new_css(context, &pool, info)
                    .map_err(|error| error.record())?;
                let handle = access.install_device(context, index, device)
                    .map_err(|status| ids::AFNSYEX013E(status.raw()))?;
                grants.push(Grant::new(ObjectType::Device, handle))
                    .map_err(|_| ids::AFNHLIO003E)?;
                devices += 1;
                Ok(())
            })();
            install_error = result.err();
            install_error.is_none()
        })
        .map_err(|error| {
            ids::AFNHLIO002E(error.set.into(), error.number, error.condition.into())
        })?;
        if let Some(error) = install_error {
            return Err(error);
        }
        log!(AFNHLIO001I, devices);
        let owner = access
            .boot_space(root_space)
            .map_err(|status| ids::AFNSYEX013E(status.raw()))?;
        let table = owner.exclusive().ok_or(ids::AFNSYEX008E)?;
        let header = Header {
            cpu: cpu.get(),
            grant_count: grants.len() as u16,
            first_vacant: count + 1,
            vacant_count: VACANT_SLOTS,
        };
        map_manifest(
            context,
            frames,
            dat,
            table,
            manifest_address,
            header,
            &grants,
        )?;
        space = Some(
            owner
                .reference()
                .try_clone()
                .map_err(|error| error.record())?,
        );
        Ok(Context::new(
            entry,
            stack,
            [
                funding.raw(),
                u64::from(count),
                u64::from(cpu.get()),
                root_space.raw(),
                manifest_address.get(),
            ],
        ))
    })();
    match (prepare, objects, space) {
        (Ok(registers), Some(mut objects), Some(space)) => {
            let attach = (|| {
                let budget = Budget::allocate(context, &pool)?;
                let attached = budget
                    .get()
                    .configure(context, cpu, QUOTA_NS, PERIOD_NS, PRIORITY)
                    .and_then(|()| Budget::bind(&budget, context, PRIORITY));
                budget.release(context, |_, _| {});
                attached
            })();
            match attach {
                Ok(budget) => {
                    // The boot task has a normal Thread capability. Publish
                    // its identity before dispatch so WINDOW operations and
                    // remote revocation use the same ownership path as every
                    // later Thread.
                    let identity = objects
                        .access()
                        .take_scheduler_identity(context, root_thread.ok_or(ids::AFNSYEX008E)?)
                        .map_err(|status| ids::AFNSYEX013E(status.raw()))?;
                    scheduler
                        .spawn_with_identity(
                            context,
                            &pool,
                            registers,
                            space,
                            objects,
                            Some(identity),
                            PRIORITY,
                            budget,
                        )
                        .map_err(|error| error.record())
                }
                Err(error) => {
                    objects.destroy(context);
                    space.close(context);
                    Err(error.record())
                }
            }
        }
        (Err(record), objects, space) => {
            if let Some(objects) = objects {
                objects.destroy(context);
            }
            if let Some(space) = space {
                space.close(context);
            }
            if let Some(owner) = owner {
                owner.close(context);
            }
            Err(record)
        }
        (Ok(_), _, _) => terminate(Some(ids::AFNSYEX008E)),
    }
}

fn map_manifest<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &Dat,
    space: &mut AddressSpace<'a, 'ipl>,
    address: VirtAddr,
    header: Header,
    grants: &[Grant],
) -> Result<(), Record> {
    let mut backing = dat
        .allocate(frames, context, Granule::Page)
        .map_err(|error| error.record())?;
    let populate = (|| {
        backing.write(0, &header.encode())?;
        for (index, grant) in grants.iter().enumerate() {
            backing.write(HEADER_BYTES + index * GRANT_BYTES, &grant.encode())?;
        }
        Ok::<_, crate::mm::dat::DatError>(())
    })();
    if let Err(error) = populate {
        backing.release(context);
        return Err(error.record());
    }
    if let Err((error, backing)) = space.map(context, address, backing, Permissions::ReadOnly) {
        backing.release(context);
        return Err(error.record());
    }
    Ok(())
}

fn pool_reserve(command_line: &CommandLine<'_>, free_bytes: u64) -> Result<NonZeroUsize, Record> {
    const MIB: usize = 1 << 20;
    const PAGES_PER_MIB: usize = MIB / PAGE_SIZE as usize;
    const DEFAULT_MAX_PAGES: usize = 64 * PAGES_PER_MIB;

    let option = command_line
        .value(CMDLINE_POOL_RESERVE)
        .map_err(|_| ids::AFNMMBT009E)?;
    if let Some(bytes) = option {
        return str::from_utf8(bytes)
            .ok()
            .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|value| value.parse::<usize>().ok())
            .and_then(|mib| mib.checked_mul(PAGES_PER_MIB))
            .filter(|&pages| pages <= (u64::MAX / PAGE_SIZE) as usize)
            .and_then(NonZeroUsize::new)
            .ok_or(ids::AFNMMBT009E);
    }

    let default = ((free_bytes / PAGE_SIZE) as usize / 16).clamp(1, DEFAULT_MAX_PAGES);
    Ok(NonZeroUsize::new(default).unwrap_or(NonZeroUsize::MIN))
}

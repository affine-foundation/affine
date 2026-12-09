// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    budget::{BoundBudget, Budget, BudgetRef},
    cspace::{CSpace, SlotGrowth, SlotReservation},
    device::{DeviceRef, Scope as DeviceScope},
    fault::Binding,
    port::{Port, PortRef, Reply},
    scheduler::{Inbox, Thread},
    signal::SignalRef,
    task::{TaskMember, SharedTask, TaskRef, ThreadDomain},
};
use crate::{
    hal::zarch::cpu::{
        art::ArtContext, clock::TimingFacilities, inventory::LogicalCpuId, percpu, spin::SpinWait,
        types::STACK_FRAME_SIZE, user::Context,
    },
    libk::object_ref::ObjectRef,
    mm::{
        boot::PAGE_SIZE,
        dat::{
            AddressSpace, Dat, Mapping, Permissions, Root, SpaceOwner, SpaceQuiesce, SpaceRef, SpaceRetirement,
            SpaceRetirementStep, UserCopyError,
        },
        frames::{FRAME_RANK, FrameAllocator, FrameRun},
        hhdm::KERNEL_VIRTUAL_OFFSET,
        lineage::{Lineage, LiveUse, Revocation},
        pool::{Pool, PoolUsage},
        region::{Region, RegionRef},
    },
    sync::{KernelContext, QSpinLock},
};
use affine_uf::{
    address::VirtAddr,
    device::EckdExtent,
    fault::Actions,
    object::{CSpaceSize, Handle, ObjectType, Rights},
    status::StatusCode,
    thread::{InitialRegisters, ThreadExit, ThreadState},
};
use core::{
    cell::{RefCell, UnsafeCell},
    marker::PhantomPinned,
    ops::{Deref, DerefMut},
    pin::Pin,
    ptr::{self, NonNull},
    sync::atomic::{AtomicBool, AtomicPtr, Ordering},
};
mod access;

#[cfg(feature = "ipl-tests")]
#[path = "../../tests/ipl/cspace_contention.rs"]
pub(crate) mod ipl_cspace;
mod task;

use intrusive_collections::{
    LinkedList, LinkedListAtomicLink, LinkedListLink, UnsafeRef, intrusive_adapter,
};

use crate::mm::lineage::CapabilitySlot;

const MANAGE_QUERY: Rights = Rights::MANAGE.union(Rights::QUERY);
const POOL_RIGHTS: Rights = MANAGE_QUERY.union(Rights::DUP).union(Rights::REVOKE);

/// Authority installed for one execution domain.
pub struct ObjectSpace<'a, 'ipl> {
    table: OwnedCSpace<'a, 'ipl>,
    dat: &'a Dat,
}

pub struct ObjectAccess<'scope, 'a, 'ipl> {
    slots: SlotAccess<'scope, 'a, 'ipl>,
    dat: &'a Dat,
}

pub(crate) enum SpaceEditError {
    Contended,
    Rejected(StatusCode),
}

pub(super) type CSpaceGrowth<'a, 'ipl> = SlotGrowth<'a, 'ipl, Capability<'a, 'ipl>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CSpaceCreation {
    pub(crate) funding: Handle,
    pub(crate) slot: u32,
    pub(crate) rights: Rights,
    pub(crate) size: CSpaceSize,
}

enum Object<'a, 'ipl> {
    Pool(Pool<'a, 'ipl>),
    Region(RegionRef<'a, 'ipl>),
    Space(SpaceOwner<'a, 'ipl>),
    Budget(BudgetRef<'a, 'ipl>),
    Port {
        port: PortRef<'a, 'ipl>,
        badge: u64,
        receive_closed: bool,
    },
    Signal(SignalRef<'a, 'ipl>),
    Device {
        device: DeviceRef<'a, 'ipl>,
        scope: DeviceScope,
    },
    DeviceInventory(u64),
    Reply(Reply<'a, 'ipl>),
    Thread(ThreadRef<'a, 'ipl>),
    Task(TaskRef<'a, 'ipl>),
    CSpace(OwnedCSpace<'a, 'ipl>),
}

pub(crate) struct Capability<'a, 'ipl> {
    object: Object<'a, 'ipl>,
    rights: Rights,
    lineage: Lineage<'a, 'ipl>,
}

pub(crate) type IpcTransfers<'a, 'ipl> =
    [Option<Capability<'a, 'ipl>>; affine_uf::ipc::MESSAGE_TRANSFERS_MAX];

pub(crate) fn release_ipc_transfers(
    context: &mut KernelContext<'_>,
    transfers: IpcTransfers<'_, '_>,
) {
    for transfer in transfers.into_iter().flatten() {
        retire_capability(context, transfer);
    }
}

impl<'a, 'ipl> Capability<'a, 'ipl> {
    fn root(object: Object<'a, 'ipl>, rights: Rights) -> Self {
        Self {
            object,
            rights,
            lineage: Lineage::new(),
        }
    }

    fn require(&self, rights: Rights) -> Result<(), StatusCode> {
        self.lineage.check_live()?;
        if self.rights.contains(rights) {
            Ok(())
        } else {
            Err(StatusCode::MISSING_RIGHT)
        }
    }

    pub(crate) fn lineage(&self) -> &Lineage<'a, 'ipl> {
        &self.lineage
    }

    pub(super) fn lend_region(&self) -> Result<RegionRef<'a, 'ipl>, StatusCode> {
        let Object::Region(region) = &self.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        self.lineage.check_live()?;
        Ok(region.try_clone()?)
    }

    fn derive(
        &mut self,
        context: &mut KernelContext<'_>,
        storage: &FrameRun<'a, 'ipl>,
        location: Option<CapabilitySlot>,
        rights: Rights,
        new_badge: Option<u64>,
    ) -> Result<Self, StatusCode> {
        if new_badge.is_some() && !matches!(self.object, Object::Port { .. }) {
            return Err(StatusCode::WRONG_TYPE);
        }
        let mut required = rights | Rights::DUP;
        if new_badge.is_some() {
            required |= Rights::SET_BADGE;
        }
        let object = match &self.object {
            Object::Pool(pool) => {
                self.require(required)?;
                Object::Pool(pool.duplicate(context)?)
            }
            Object::Port { port, badge, .. } => {
                self.require(required)?;
                let port = port.try_clone()?;
                if rights.contains(Rights::READ) {
                    port.get().add_receive_cap(context);
                }
                Object::Port {
                    port,
                    badge: new_badge.unwrap_or(*badge),
                    receive_closed: false,
                }
            }
            Object::Region(region) => {
                self.require(required)?;
                Object::Region(region.try_clone()?)
            }
            Object::Signal(signal) => {
                self.require(required)?;
                Object::Signal(signal.try_clone()?)
            }
            Object::Device { device, scope } => {
                self.require(required)?;
                Object::Device {
                    device: device.try_clone()?,
                    scope: *scope,
                }
            }
            _ => return Err(StatusCode::UNSUPPORTED),
        };
        match self.lineage.derive(context, storage, location) {
            Ok(lineage) => Ok(Self {
                object,
                rights,
                lineage,
            }),
            Err(status) => {
                retire_capability(context, Self::root(object, rights));
                Err(status)
            }
        }
    }

    fn pool(&self, rights: Rights) -> Result<&Pool<'a, 'ipl>, StatusCode> {
        let Object::Pool(pool) = &self.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        self.require(rights)?;
        Ok(pool)
    }

    fn retire(self, context: &mut KernelContext<'_>, pending: &mut ObjectRetirement<'a, 'ipl>) {
        match self.object {
            Object::Pool(pool) => pool.close(context),
            Object::Region(region) => region.release(context, |_, _| {}),
            Object::Space(space) => pending.space = space.retire(),
            Object::Budget(budget) => budget.release(context, |_, _| {}),
            Object::Port {
                port,
                receive_closed,
                ..
            } => {
                if self.rights.contains(Rights::READ)
                    && (receive_closed || port.get().close_receive_cap(context))
                {
                    self.lineage.set_slot(context, None);
                    pending.port = Some((port, self.lineage));
                    return;
                }
                port.release(context, |_, _| {});
            }
            Object::Signal(signal) => signal.close(context),
            Object::Device { device, .. } => super::device::release(device, context),
            Object::DeviceInventory(_) => {}
            Object::Reply(reply) => reply.abandon(context),
            Object::Thread(thread) => retire_thread(context, thread, pending),
            Object::Task(task) => SharedTask::close(task, context),
            Object::CSpace(cspace) => pending.cspaces.push_front(cspace.into_closing()),
        }
        self.lineage.set_slot(context, None);
        self.lineage.release(context);
    }

    fn managed_cspace(&self) -> Result<&CSpaceRecord<'a, 'ipl>, StatusCode> {
        let Object::CSpace(cspace) = &self.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        self.require(Rights::MANAGE)?;
        Ok(unsafe { cspace.0.as_ref() })
    }

    fn managed_space(
        &mut self,
    ) -> Result<(&mut SpaceOwner<'a, 'ipl>, &Lineage<'a, 'ipl>), StatusCode> {
        let Object::Space(space) = &mut self.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        self.lineage.check_live()?;
        if !self.rights.contains(Rights::MANAGE) {
            return Err(StatusCode::MISSING_RIGHT);
        }
        Ok((space, &self.lineage))
    }
}

pub(crate) struct ThreadRecord<'a, 'ipl> {
    pub(super) incarnation: u64,
    pub(super) active: AtomicPtr<Thread<'a, 'ipl>>,
    window_inbox: AtomicPtr<Inbox<'a, 'ipl>>,
    pub(super) window_link: LinkedListAtomicLink,
    pub(super) task_link: LinkedListAtomicLink,
    pub(super) task_close_link: LinkedListAtomicLink,
    pub(super) window_request: QSpinLock<Option<ThreadRef<'a, 'ipl>>, 2>,
    frames: &'a FrameAllocator<'ipl>,
    snapshot: QSpinLock<ThreadSnapshot, 3>,
    fault: QSpinLock<FaultState<'a, 'ipl>, 2>,
    fault_entry: LiveUse,
    // A control-page Wait may point here. Its active Thread retains this
    // record until the Wait unregisters, and the live-use index protects slots.
    pub(super) ipc_transfer_uses: [LiveUse; affine_uf::ipc::MESSAGE_TRANSFERS_MAX],
    pub(super) lend_wake: super::port::LendWake<'a, 'ipl>,
    setup: QSpinLock<ThreadSetup<'a, 'ipl>, 2>,
}

// `active` and `window_inbox` use release/acquire publication. Inbox queue
// operations protect `window_link`; ranked locks protect the Cells in the
// snapshot, fault state, requests, and setup. The frame allocator's live-use
// index protects the embedded registrations.
unsafe impl Send for ThreadRecord<'_, '_> {}
unsafe impl Sync for ThreadRecord<'_, '_> {}

struct ThreadSetup<'a, 'ipl> {
    cpu: Option<LogicalCpuId>,
    control: Option<FrameRun<'a, 'ipl>>,
    art: Option<ArtContext<'a, 'ipl>>,
    configuration: Option<ThreadConfiguration<'a, 'ipl>>,
}

enum ThreadSnapshot {
    Inactive,
    Live {
        state: ThreadState,
        instruction_and_stack: [u64; 2],
        wait_generation: u64,
    },
    Retired(ThreadExit),
}

struct FaultState<'a, 'ipl> {
    binding: Option<Binding<'a, 'ipl>>,
    status: StatusCode,
    generation: u64,
    closed: bool,
}

impl<'a, 'ipl> ThreadRecord<'a, 'ipl> {
    pub(super) fn publish_scheduler(
        &self,
        context: &mut KernelContext<'_>,
        inbox: Option<&'a Inbox<'a, 'ipl>>,
        thread: *mut Thread<'a, 'ipl>,
        cpu: LogicalCpuId,
    ) {
        self.setup.with(context, |setup, _| {
            debug_assert!(setup.cpu.is_none() || setup.cpu == Some(cpu));
            setup.cpu = Some(cpu);
        });
        if let Some(inbox) = inbox {
            self.window_inbox
                .store(ptr::from_ref(inbox).cast_mut(), Ordering::Release);
        }
        self.active.store(thread, Ordering::Release);
    }

    pub(crate) fn request_window_revocation(
        &self,
        context: &mut KernelContext<'_>,
        thread: &ThreadRef<'a, 'ipl>,
    ) {
        // The budget fixes the owner CPU at configuration. Only its
        // scheduler dereferences the published execution record.
        let inbox = self.window_inbox.load(Ordering::Acquire);
        if let Some(inbox) = unsafe { inbox.as_ref() }
            && let Some(cpu) = self
                .cpu(context)
                .and_then(|id| crate::hal::zarch::cpu::inventory::CPUS.online(id))
        {
            inbox.revoke_windows(context, cpu, thread);
        }
    }
    pub(super) fn fault_binding(
        &self,
        context: &mut KernelContext<'_>,
    ) -> Result<Binding<'a, 'ipl>, StatusCode> {
        let (port, actions, lineage) = self.fault.with(context, |fault, _| {
            let binding = fault
                .binding
                .as_ref()
                .ok_or(StatusCode::HANDLER_UNAVAILABLE)?;
            let lineage = binding.lineage.admit()?;
            Ok::<_, StatusCode>((binding.port.try_clone(), binding.actions, lineage))
        })?;
        match port {
            Ok(port) => Ok(Binding {
                port,
                actions,
                lineage,
            }),
            Err(error) => {
                lineage.release(context);
                Err(error.into())
            }
        }
    }

    pub(super) fn publish_fault(
        &self,
        context: &mut KernelContext<'_>,
        status: StatusCode,
        generation: u64,
    ) {
        self.fault.with(context, |fault, _| {
            fault.status = status;
            fault.generation = generation;
        });
    }

    pub(super) fn close_fault(&self, context: &mut KernelContext<'_>) {
        let binding = self.fault.with(context, |fault, held| {
            fault.closed = true;
            self.take_fault_binding(held, fault)
        });
        if let Some(binding) = binding {
            binding.release(context);
        }
    }

    fn take_fault_binding(
        &self,
        context: &mut KernelContext<'_, 2>,
        fault: &mut FaultState<'a, 'ipl>,
    ) -> Option<Binding<'a, 'ipl>> {
        let binding = fault.binding.take()?;
        if binding.lineage.descendant_identity().is_some() {
            unsafe {
                self.frames
                    .unregister_live_uses(context, core::slice::from_ref(&self.fault_entry))
            };
        }
        Some(binding)
    }

    pub(crate) fn revoke_fault_port(
        &self,
        context: &mut KernelContext<'_>,
        descendant: core::num::NonZeroU64,
    ) -> bool {
        let binding = self.fault.with(context, |fault, held| {
            let binding = fault.binding.as_ref()?;
            if binding.lineage.descendant_identity() != Some(descendant) {
                return None;
            }
            self.take_fault_binding(held, fault)
        });
        if let Some(binding) = binding {
            binding.release(context);
            true
        } else {
            false
        }
    }

    pub(super) fn fault_status(
        &self,
        context: &mut KernelContext<'_>,
    ) -> Result<[u64; 3], StatusCode> {
        self.fault.with(context, |fault, _| {
            if fault.closed {
                return Err(StatusCode::PEER_CLOSED);
            }
            Ok([u64::from(fault.status.raw()), fault.generation, 0])
        })
    }

    fn release_configuration(
        &self,
        context: &mut KernelContext<'_>,
        pending: &mut ObjectRetirement<'a, 'ipl>,
    ) {
        let (control, art, configuration) = self.setup.with(context, |setup, _| {
            (
                setup.control.take(),
                setup.art.take(),
                setup.configuration.take(),
            )
        });
        if let Some(configuration) = configuration {
            let member = configuration.retire(context, pending);
            assert!(member.is_none(), "ADMITTED THREAD LOST ITS TASK OWNER");
        }
        if let Some(control) = control {
            unsafe { control.release(context) };
        }
        if let Some(art) = art {
            unsafe { art.release(context) };
        }
    }

    pub(crate) fn read_snapshot(
        &self,
        context: &mut KernelContext<'_>,
    ) -> Result<[u64; 3], StatusCode> {
        self.snapshot.with(context, |snapshot, _| match *snapshot {
            ThreadSnapshot::Live {
                state,
                instruction_and_stack: [instruction, stack],
                ..
            } => Ok([state as u64, instruction, stack]),
            ThreadSnapshot::Inactive | ThreadSnapshot::Retired(_) => Err(StatusCode::PEER_CLOSED),
        })
    }

    pub(super) fn wait_generation(
        &self,
        context: &mut KernelContext<'_>,
    ) -> Result<u64, StatusCode> {
        self.snapshot.with(context, |snapshot, _| match *snapshot {
            ThreadSnapshot::Live {
                wait_generation, ..
            } => Ok(wait_generation),
            ThreadSnapshot::Inactive => Ok(0),
            ThreadSnapshot::Retired(_) => Err(StatusCode::PEER_CLOSED),
        })
    }

    pub(super) fn publish_snapshot<const RANK: u8>(
        &self,
        context: &mut KernelContext<'_, RANK>,
        state: ThreadState,
        instruction_and_stack: [u64; 2],
        wait_generation: u64,
    ) {
        self.snapshot.with(context, |snapshot, _| {
            *snapshot = ThreadSnapshot::Live {
                state,
                instruction_and_stack,
                wait_generation,
            };
        });
    }

    pub(super) fn publish_exit<const RANK: u8>(
        &self,
        context: &mut KernelContext<'_, RANK>,
        reason: ThreadExit,
    ) {
        self.snapshot.with(context, |snapshot, _| {
            *snapshot = ThreadSnapshot::Retired(reason)
        });
    }

    pub(crate) fn exit_info(
        &self,
        context: &mut KernelContext<'_>,
    ) -> Result<[u64; 3], StatusCode> {
        self.snapshot.with(context, |snapshot, _| match *snapshot {
            ThreadSnapshot::Retired(outcome) => Ok(outcome.words()),
            ThreadSnapshot::Inactive | ThreadSnapshot::Live { .. } => Err(StatusCode::WOULD_BLOCK),
        })
    }

    pub(super) fn cpu(&self, context: &mut KernelContext<'_>) -> Option<LogicalCpuId> {
        self.setup.with(context, |setup, _| setup.cpu)
    }

    pub(super) fn configured(&self, context: &mut KernelContext<'_>) -> bool {
        self.setup
            .with(context, |setup, _| setup.configuration.is_some())
    }

    pub(super) fn inspect_configuration(
        &self,
        context: &mut KernelContext<'_>,
    ) -> Result<[u64; 3], StatusCode> {
        self.setup.with(context, |setup, _| {
            if let Some(configuration) = &setup.configuration {
                let [instruction, stack] = configuration.registers.instruction_and_stack();
                Ok([ThreadState::Configured as u64, instruction, stack])
            } else if setup.control.is_some() {
                Ok([ThreadState::Unconfigured as u64, 0, 0])
            } else {
                Err(StatusCode::PEER_CLOSED)
            }
        })
    }

    pub(super) fn inactive_status(&self, context: &mut KernelContext<'_>) -> StatusCode {
        self.setup.with(context, |setup, _| setup.inactive_status())
    }
}

impl ThreadSetup<'_, '_> {
    fn check_configurable(&self) -> Result<(), StatusCode> {
        if self.configuration.is_some() {
            Err(StatusCode::BUSY)
        } else if self.control.is_none() {
            Err(StatusCode::PEER_CLOSED)
        } else if self.art.is_none() {
            Err(StatusCode::NOT_QUIESCENT)
        } else {
            Ok(())
        }
    }

    fn inactive_status(&self) -> StatusCode {
        if self.control.is_some() {
            StatusCode::NOT_QUIESCENT
        } else {
            StatusCode::PEER_CLOSED
        }
    }
}

pub(crate) type ThreadRef<'a, 'ipl> = ObjectRef<'a, 'ipl, ThreadRecord<'a, 'ipl>>;

#[derive(Clone, Copy)]
pub(crate) struct PublishedThread(NonNull<()>);

impl PublishedThread {
    pub(crate) unsafe fn retain<'a, 'ipl>(self) -> Option<ThreadRef<'a, 'ipl>> {
        unsafe { ObjectRef::retain_published(self.0) }
    }

    pub(crate) fn from_ref<'a, 'ipl>(thread: &ThreadRef<'a, 'ipl>) -> Self {
        Self(thread.published_address())
    }
}

struct ThreadConfiguration<'a, 'ipl> {
    registers: Context,
    art: ArtContext<'a, 'ipl>,
    domain: ThreadDomain<'a, 'ipl>,
    priority: u8,
    budget: BoundBudget<'a, 'ipl>,
}

impl<'a, 'ipl> ThreadConfiguration<'a, 'ipl> {
    fn retire(
        self,
        context: &mut KernelContext<'_>,
        pending: &mut ObjectRetirement<'a, 'ipl>,
    ) -> Option<TaskMember<'a, 'ipl>> {
        unsafe { self.art.release(context) };
        self.budget.release(context);
        self.domain.retire(pending)
    }
}

pub(crate) struct PreparedThread<'a, 'ipl> {
    pub(super) identity: ThreadRef<'a, 'ipl>,
    pub(super) control: FrameRun<'a, 'ipl>,
    pub(super) registers: Context,
    pub(super) art: ArtContext<'a, 'ipl>,
    pub(super) domain: ThreadDomain<'a, 'ipl>,
    pub(super) priority: u8,
    pub(super) budget: BoundBudget<'a, 'ipl>,
}

impl<'a, 'ipl> PreparedThread<'a, 'ipl> {
    fn new(
        identity: ThreadRef<'a, 'ipl>,
        control: FrameRun<'a, 'ipl>,
        configuration: ThreadConfiguration<'a, 'ipl>,
    ) -> Self {
        let ThreadConfiguration {
            registers,
            art,
            domain,
            priority,
            budget,
        } = configuration;
        Self {
            identity,
            control,
            registers,
            art,
            domain,
            priority,
            budget,
        }
    }
}

struct CSpaceRecord<'a, 'ipl> {
    link: LinkedListLink,
    frame: Option<FrameRun<'a, 'ipl>>,
    busy: AtomicBool,
    slots: UnsafeCell<Option<CSpace<'a, 'ipl, Capability<'a, 'ipl>>>>,
    // Retain Devices with CSpace-owned I/O state through teardown even if
    // the driver moves or closes its handle.
    // Access to this list is serialized by the CSpace gate.
    devices: RefCell<heapless::Vec<DeviceRef<'a, 'ipl>, { affine_uf::bootstrap::MAX_GRANTS }>>,
    incarnation: u64,
    _pinned: PhantomPinned,
}

intrusive_adapter!(ClosingCSpace<'a, 'ipl> =
    Pin<UnsafeRef<CSpaceRecord<'a, 'ipl>>>: CSpaceRecord<'a, 'ipl> { link => LinkedListLink });

/// The only owner of a descriptor while its CSpace handle is live.
pub(super) struct OwnedCSpace<'a, 'ipl>(NonNull<CSpaceRecord<'a, 'ipl>>);

// The administrative owner is transferred by value. Revokers pin the
// descriptor through the allocator index and serialize slot access.
unsafe impl Send for OwnedCSpace<'_, '_> {}
// Slot access uses the gate. Only the owner can consume it for retirement.
unsafe impl Sync for OwnedCSpace<'_, '_> {}

impl<'a, 'ipl> OwnedCSpace<'a, 'ipl> {
    pub(super) fn grow_initial(
        &mut self,
        context: &mut KernelContext<'_>,
        target: u32,
    ) -> Result<bool, StatusCode> {
        self.access().grow_one_page(context, target)
    }

    fn new(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        size: CSpaceSize,
    ) -> Result<Self, StatusCode> {
        const {
            assert!(size_of::<CSpaceRecord<'_, '_>>() <= PAGE_SIZE as usize);
            assert!(align_of::<CSpaceRecord<'_, '_>>() <= PAGE_SIZE as usize);
        }
        if size.initial > size.maximum {
            return Err(StatusCode::LIMIT_EXCEEDED);
        }
        let frame = pool.allocate_page(context)?;
        let mut slots = match CSpace::new(context, pool, size.initial, size.maximum) {
            Ok(slots) => slots,
            Err(error) => {
                // The descriptor frame was reserved but never published.
                unsafe { frame.release(context) };
                return Err(error.into());
            }
        };
        let incarnation = slots.incarnation().get();
        let record = frame.virtual_range().start().get() as *mut CSpaceRecord<'a, 'ipl>;
        slots.set_descriptor(unsafe { NonNull::new_unchecked(record.cast()) });
        // The exclusive frame fits the descriptor and remains reserved
        // until after the record is unlinked and destroyed in place.
        unsafe {
            record.write(CSpaceRecord {
                link: LinkedListLink::new(),
                frame: Some(frame),
                busy: AtomicBool::new(false),
                slots: UnsafeCell::new(Some(slots)),
                devices: RefCell::new(heapless::Vec::new()),
                incarnation,
                _pinned: PhantomPinned,
            });
            Ok(Self(NonNull::new_unchecked(record)))
        }
    }

    fn access(&self) -> SlotAccess<'_, 'a, 'ipl> {
        unsafe { self.0.as_ref() }.access()
    }

    fn incarnation(&self) -> u64 {
        // The live owner retains the record for this borrow.
        unsafe { self.0.as_ref() }.incarnation
    }

    fn into_closing(self) -> Pin<UnsafeRef<CSpaceRecord<'a, 'ipl>>> {
        // Transfer the sole owned descriptor to the list. Its address stays
        // fixed and no mutable access is possible through the moved owner.
        unsafe { Pin::new_unchecked(UnsafeRef::from_raw(self.0.as_ptr())) }
    }
}

struct SlotAccess<'scope, 'a, 'ipl>(&'scope CSpaceRecord<'a, 'ipl>);

impl<'a, 'ipl> CSpaceRecord<'a, 'ipl> {
    fn access(&self) -> SlotAccess<'_, 'a, 'ipl> {
        if let Some(guard) = self.try_access() {
            return guard;
        }
        // Synchronous access by members and remote revocation share this gate.
        let cpu = percpu::current().unwrap();
        let mut wait = SpinWait::new(cpu);
        loop {
            if !self.busy.load(Ordering::Relaxed)
                && let Some(guard) = self.try_access()
            {
                return guard;
            }
            wait.relax(None);
        }
    }

    fn try_access(&self) -> Option<SlotAccess<'_, 'a, 'ipl>> {
        self.busy
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()?;
        Some(SlotAccess(self))
    }
}

impl<'a, 'ipl> Deref for SlotAccess<'_, 'a, 'ipl> {
    type Target = CSpace<'a, 'ipl, Capability<'a, 'ipl>>;

    fn deref(&self) -> &Self::Target {
        unsafe { (&*self.0.slots.get()).as_ref().unwrap() }
    }
}

impl DerefMut for SlotAccess<'_, '_, '_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { (&mut *self.0.slots.get()).as_mut().unwrap() }
    }
}

impl Drop for SlotAccess<'_, '_, '_> {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
    }
}

/// The allocator index lock pins the descriptor and the indexed location.
pub(crate) unsafe fn take_revoked_slot<'a, 'ipl>(
    context: &mut KernelContext<'_, FRAME_RANK>,
    location: CapabilitySlot,
    identity: core::num::NonZeroU64,
    drain_pool: impl FnOnce(&mut KernelContext<'_, FRAME_RANK>, &Pool<'a, 'ipl>) -> bool,
) -> Option<Capability<'a, 'ipl>> {
    let descriptor = location.descriptor?.cast::<CSpaceRecord<'a, 'ipl>>();
    let descriptor = unsafe { descriptor.as_ref() };
    let mut slots = descriptor.try_access()?;
    if slots.incarnation() != location.cspace {
        return None;
    }
    let capability = slots.get_mut(location.handle).ok()?;
    if capability.lineage.descendant_identity() != Some(identity) {
        return None;
    }
    if let Object::Port {
        port,
        receive_closed,
        ..
    } = &mut capability.object
        && capability.rights.contains(Rights::READ)
    {
        if !*receive_closed {
            port.get().close_receive_cap(context);
            *receive_closed = true;
        }
        if port.get().drain_closed_sender(context) {
            return None;
        }
        capability.rights.remove(Rights::READ);
    }
    if let Object::Pool(pool) = &capability.object
        && drain_pool(context, pool)
    {
        return None;
    }
    slots.remove(location.handle).ok()
}

pub(crate) fn retire_capability(context: &mut KernelContext<'_>, capability: Capability<'_, '_>) {
    let mut pending = ObjectRetirement::new();
    capability.retire(context, &mut pending);
    pending.drain(context);
}

/// Owns unpublished resources until each kernel-visible use has drained.
pub(super) struct ObjectRetirement<'a, 'ipl> {
    cspaces: LinkedList<ClosingCSpace<'a, 'ipl>>,
    space: Option<SpaceRetirement<'a, 'ipl>>,
    port: Option<(PortRef<'a, 'ipl>, Lineage<'a, 'ipl>)>,
}

// The list owns the closing descriptors just as OwnedCSpace owned them
// before admission. A batch releases all slot borrows before transfer.
// The descriptor gate still serializes revokers' indexed access.
unsafe impl Send for ObjectRetirement<'_, '_> {}

pub(super) enum RetirementProgress {
    Contended,
    Pending,
    Invalidated,
    Complete,
}

impl<'a, 'ipl> ObjectRetirement<'a, 'ipl> {
    pub(super) fn discard_cspace(cspace: OwnedCSpace<'a, 'ipl>) -> Self {
        let mut work = Self::new();
        work.cspaces.push_front(cspace.into_closing());
        work
    }

    pub(super) fn new() -> Self {
        Self {
            cspaces: LinkedList::new(ClosingCSpace::new()),
            space: None,
            port: None,
        }
    }

    pub(super) fn retire_space(&mut self, space: SpaceRef<'a, 'ipl>) {
        assert!(self.space.is_none());
        self.space = space.retire();
    }

    pub(super) fn from_space(space: SpaceRef<'a, 'ipl>) -> Option<Self> {
        let mut work = Self::new();
        work.retire_space(space);
        (!work.is_empty()).then_some(work)
    }

    fn is_empty(&self) -> bool {
        self.cspaces.is_empty() && self.space.is_none() && self.port.is_none()
    }

    pub(super) fn step(&mut self, context: &mut KernelContext<'_>) -> RetirementProgress {
        self.step_with(context, false)
    }

    fn step_with(&mut self, context: &mut KernelContext<'_>, synchronous: bool) -> RetirementProgress {
        if let Some(space) = &mut self.space {
            match space.step(context, synchronous) {
                SpaceRetirementStep::Waiting => return RetirementProgress::Contended,
                SpaceRetirementStep::Invalidated => return RetirementProgress::Invalidated,
                SpaceRetirementStep::Draining => {}
                SpaceRetirementStep::Complete => self.space.take().unwrap().finish(context),
            }
        } else if let Some((port, _)) = &self.port {
            if !port.get().drain_closed_sender(context) {
                let (port, lineage) = self.port.take().unwrap();
                port.release(context, |_, _| {});
                lineage.release(context);
            }
        } else if let Some(node) = self.cspaces.pop_front() {
            // This owner keeps the descriptor stable between steps. Indexed
            // revokers can still take individual slots through the gate.
            let record = unsafe { UnsafeRef::into_raw(Pin::into_inner_unchecked(node)) };
            let Some(mut slots) = (unsafe { &*record }).try_access() else {
                self.cspaces
                    .push_front(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(record)) });
                return RetirementProgress::Contended;
            };
            let device = slots.0.devices.borrow_mut().pop();
            if let Some(device) = device {
                super::device::close_cspace(&device, context, slots.incarnation());
                super::device::release(device, context);
                drop(slots);
                self.cspaces
                    .push_front(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(record)) });
            } else if let Some(cap) = slots.pop_retiring(context) {
                if let Some(cap) = &cap {
                    cap.lineage.set_slot(context, None);
                }
                drop(slots);
                self.cspaces
                    .push_front(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(record)) });
                if let Some(cap) = cap {
                    cap.retire(context, self);
                }
            } else {
                let empty = unsafe { (&mut *slots.0.slots.get()).take().unwrap() };
                drop(slots);
                empty.destroy(context, |_, _| {
                    unreachable!("RETIRED CSPACE HAS A LIVE SLOT")
                });
                unsafe {
                    let frame = (*record).frame.take().unwrap();
                    ptr::drop_in_place(record);
                    frame.release(context);
                }
            }
        }
        if self.is_empty() {
            RetirementProgress::Complete
        } else {
            RetirementProgress::Pending
        }
    }

    pub(super) fn drain(mut self, context: &mut KernelContext<'_>) {
        while !matches!(self.step_with(context, true), RetirementProgress::Complete) {}
    }
}

fn retire_thread<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    thread: ThreadRef<'a, 'ipl>,
    pending: &mut ObjectRetirement<'a, 'ipl>,
) {
    thread.release_after_unpublish(context, ThreadRecord::close_fault, |record, context| {
        record.release_configuration(context, pending);
    });
}

pub(crate) fn close_thread(context: &mut KernelContext<'_>, thread: ThreadRef<'_, '_>) {
    let mut pending = ObjectRetirement::new();
    retire_thread(context, thread, &mut pending);
    pending.drain(context);
}

impl<'a, 'ipl> ObjectSpace<'a, 'ipl> {
    /// Seed the first CSpace with the kernel-supplied boot Pool capability.
    pub fn bootstrap(
        context: &mut KernelContext<'_>,
        pool: Pool<'a, 'ipl>,
        dat: &'a Dat,
        slots: u32,
        maximum: u32,
    ) -> Result<(Self, Handle), StatusCode> {
        if slots == 0 {
            pool.close(context);
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        let table = match OwnedCSpace::new(
            context,
            &pool,
            CSpaceSize {
                initial: slots,
                maximum,
            },
        ) {
            Ok(table) => table,
            Err(error) => {
                pool.close(context);
                return Err(error.into());
            }
        };
        let cap = Capability::root(Object::Pool(pool), POOL_RIGHTS);
        let installed = table.access().insert(0, cap);
        let handle = match installed {
            Ok(handle) => handle,
            Err((error, cap)) => {
                let mut pending = ObjectRetirement::new();
                pending.cspaces.push_front(table.into_closing());
                cap.retire(context, &mut pending);
                pending.drain(context);
                return Err(error.into());
            }
        };
        Ok((Self { table, dat }, handle))
    }

    pub fn access(&self) -> ObjectAccess<'_, 'a, 'ipl> {
        ObjectAccess {
            slots: self.table.access(),
            dat: self.dat,
        }
    }

    pub(super) fn try_access(&self) -> Option<ObjectAccess<'_, 'a, 'ipl>> {
        let record = unsafe { self.table.0.as_ref() };
        Some(ObjectAccess {
            slots: record.try_access()?,
            dat: self.dat,
        })
    }

    pub fn destroy(self, context: &mut KernelContext<'_>) {
        let mut pending = ObjectRetirement::new();
        self.retire(&mut pending);
        pending.drain(context);
    }

    pub(super) fn retire(self, pending: &mut ObjectRetirement<'a, 'ipl>) {
        pending.cspaces.push_front(self.table.into_closing());
    }
}

pub(crate) fn mapping_permissions(rights: Rights) -> Result<Permissions, StatusCode> {
    match rights {
        Rights::READ => Ok(Permissions::ReadOnly),
        rights if rights == Rights::READ | Rights::WRITE => Ok(Permissions::ReadWrite),
        rights if rights == Rights::READ | Rights::EXEC => Ok(Permissions::ReadExecute),
        _ => Err(StatusCode::INVALID_ARGUMENT),
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ThreadTarget {
    Private { space: Handle, cspace: Handle },
    Shared(Handle),
}

pub(super) struct UnstartedRetirement<'a, 'ipl> {
    pub(super) control: FrameRun<'a, 'ipl>,
    pub(super) work: ObjectRetirement<'a, 'ipl>,
    pub(super) member: Option<TaskMember<'a, 'ipl>>,
}

impl<'a, 'ipl> ThreadRecord<'a, 'ipl> {
    pub(super) fn retire_before_start(
        &self,
        context: &mut KernelContext<'_>,
    ) -> Option<UnstartedRetirement<'a, 'ipl>> {
        let (control, art, configuration) = self.setup.with(context, |setup, _| {
            let control = setup.control.take()?;
            Some((control, setup.art.take(), setup.configuration.take()))
        })?;
        self.close_fault(context);
        let mut work = ObjectRetirement::new();
        let mut registers = [0; 2];
        let member = configuration.and_then(|configuration| {
            registers = configuration.registers.instruction_and_stack();
            configuration.retire(context, &mut work)
        });
        if let Some(art) = art {
            unsafe { art.release(context) };
        }
        self.publish_snapshot(context, ThreadState::Closing, registers, 0);
        Some(UnstartedRetirement { control, work, member })
    }
}

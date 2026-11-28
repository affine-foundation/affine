// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    budget::BoundBudget,
    device,
    fault::{Binding, Notice, Resolution},
    futex,
    objects::{ObjectAccess, ObjectSpace, PreparedThread, ThreadRecord, ThreadRef},
    port::{
        Deadline, Delivery, LendEnd, LendWake, Message, Port, PortRef, Reply, Request, ResultWords,
        Wait,
    },
    signal::SignalRef,
    syscall::{self, UserDispatchError},
    wake,
};
use crate::{
    hal::zarch::cpu::{
        art::{ArtContext, ArtError},
        clock::{
            ClockError, MONOTONIC_CLOCK, TimingFacilities, TodTicks,
            timer::{TimerError, TimerInterrupt},
        },
        facility::Facility,
        interrupt,
        inventory::{CPUS, LogicalCpuId},
        ipi, irq,
        percpu::PerCpu,
        program_fault::ProgramFault,
        sigp::{SignalError, SignalFailure},
        user::{self, Event, PortOperation, ThreadOperation},
    },
    mm::{
        boot::PAGE_SIZE,
        dat::{SpaceRef, UnmapCursor},
        frames::{FrameAllocator, FrameRun},
        lineage::{Lineage, LiveUse, PublishedUse, REVOCATION_BATCH, Revocation, RevocationStep},
        pool::{Pool, PoolError},
        region::RegionRef,
    },
    sync::{KernelContext, QSpinLock},
};
use affine_abi::{
    fault::REPLY_TOKEN_BIT,
    object::{Handle, Rights},
    status::StatusCode,
    thread::{ThreadExit, ThreadState},
};
use affine_messages::{Diagnostic, Record, ids};
use core::{
    cell::Cell,
    marker::PhantomPinned,
    mem::offset_of,
    pin::Pin,
    ptr::{self, NonNull},
    sync::atomic::{AtomicBool, Ordering},
};
use intrusive_collections::{
    KeyAdapter, LinkedList, LinkedListAtomicLink, LinkedListLink, RBTree, RBTreeLink, UnsafeRef,
    intrusive_adapter,
};

mod port_record;

const PRIORITIES: usize = 256;
const QUANTUM: TodTicks = match TodTicks::from_ns_ceil(2_000_000) {
    Some(ticks) => ticks,
    None => unreachable!(),
};

#[derive(Debug)]
pub enum Error {
    Allocation(PoolError),
    Art(ArtError),
    Clock(ClockError),
    Activation(UserDispatchError),
    Dispatch(user::DispatchError),
    IdleTimer(TimerError),
    WrongCpu,
}

impl Diagnostic for Error {
    fn record(&self) -> Record {
        match self {
            Self::Allocation(error) => error.record(),
            Self::Art(error) => error.record(),
            Self::Clock(error) => error.record(),
            Self::Activation(error) => error.record(),
            Self::Dispatch(error) => error.record(),
            Self::IdleTimer(error) => error.record(),
            Self::WrongCpu => ids::AFNSYEX008E,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Queue {
    Detached,
    Ready,
    Deferred,
    Stopped,
    Faulted,
    WaitingForControl,
    StoppedForControl,
    WaitingForPort,
    StoppedForPort,
    WaitingForFutex,
    StoppedForFutex,
}

enum WaitTarget<'a, 'ipl> {
    Port(PortRef<'a, 'ipl>, Lineage<'a, 'ipl>),
    Signal(SignalRef<'a, 'ipl>, Lineage<'a, 'ipl>),
}

struct PendingUnmap {
    handle: Handle,
    cursor: UnmapCursor,
}

struct PendingRevocation<'a, 'ipl> {
    work: Revocation<'a, 'ipl>,
    close: Option<Handle>,
}

impl<'a, 'ipl> WaitTarget<'a, 'ipl> {
    fn queue(&self) -> &Port<'a, 'ipl> {
        match self {
            Self::Port(port, _) => port.get(),
            Self::Signal(signal, _) => signal.wait_port(),
        }
    }

    fn lineage(&self) -> &Lineage<'a, 'ipl> {
        match self {
            Self::Port(_, lineage) | Self::Signal(_, lineage) => lineage,
        }
    }

    /// The owning scheduler keeps the wait and this target pinned until
    /// completion or rollback. Only the target queue may change the wait.
    unsafe fn register(
        &self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait<'a, 'ipl>,
    ) -> Result<(), StatusCode> {
        let target = match self {
            Self::Port(port, _) => PublishedUse::PortWait(port.published_address(), unsafe {
                NonNull::new_unchecked(wait.cast())
            }),
            Self::Signal(signal, _) => PublishedUse::SignalWait(signal.published(), unsafe {
                NonNull::new_unchecked(wait.cast())
            }),
        };
        unsafe {
            self.lineage()
                .register_use(context, &(*wait).revocation, target)
        }
    }

    fn release(self, context: &mut KernelContext<'_>) {
        match self {
            Self::Port(port, lineage) => {
                port.release(context, |_, _| {});
                lineage.release(context);
            }
            Self::Signal(signal, lineage) => {
                signal.close(context);
                lineage.release(context);
            }
        }
    }
}

pub(super) struct Thread<'a, 'ipl> {
    link: LinkedListLink,
    replenishment_link: RBTreeLink,
    deadline_link: RBTreeLink,
    queue: Cell<Queue>,
    control: FrameRun<'a, 'ipl>,
    identity: Option<ThreadRef<'a, 'ipl>>,
    registers: user::Context,
    art: ArtContext<'a, 'ipl>,
    space: SpaceRef<'a, 'ipl>,
    objects: ObjectSpace<'a, 'ipl>,
    incarnation: u64,
    priority: u8,
    budget: BoundBudget<'a, 'ipl>,
    turn: u64,
    unmap: Option<PendingUnmap>,
    revocation: Option<PendingRevocation<'a, 'ipl>>,
    port_wait: Option<WaitTarget<'a, 'ipl>>,
    kill_requests: LinkedList<ControlRequests<'a, 'ipl>>,
    futex_region: Option<(RegionRef<'a, 'ipl>, Lineage<'a, 'ipl>)>,
    wait_generation: u64,
    deadline: Deadline,
    reply: Option<Reply<'a, 'ipl>>,
    lent: Option<LentWindows>,
    reply_generation: u64,
    fault: Option<ProgramFault>,
    fault_generation: u64,
    _pinned: PhantomPinned,
}

struct LentWindows {
    port: u64,
    token: u64,
    slots: u8,
}

intrusive_adapter!(Threads<'a, 'ipl> =
    Pin<UnsafeRef<Thread<'a, 'ipl>>>: Thread<'a, 'ipl> { link => LinkedListLink });

intrusive_adapter!(Replenishments<'a, 'ipl> =
    Pin<UnsafeRef<Thread<'a, 'ipl>>>: Thread<'a, 'ipl> { replenishment_link => RBTreeLink });

impl<'key, 'a, 'ipl> KeyAdapter<'key> for Replenishments<'a, 'ipl> {
    type Key = u64;

    fn get_key(&self, thread: &'key Thread<'a, 'ipl>) -> u64 {
        thread.budget.eligible_at()
    }
}

intrusive_adapter!(Deadlines<'a, 'ipl> =
    Pin<UnsafeRef<Thread<'a, 'ipl>>>: Thread<'a, 'ipl> { deadline_link => RBTreeLink });

impl<'key, 'a, 'ipl> KeyAdapter<'key> for Deadlines<'a, 'ipl> {
    type Key = u64;

    fn get_key(&self, thread: &'key Thread<'a, 'ipl>) -> u64 {
        let Deadline::At(ticks) = thread.deadline else {
            unreachable!("DEADLINE TREE CONTAINS AN UNTIMED WAIT");
        };
        ticks.0
    }
}

type ThreadOwner<'a, 'ipl> = Pin<UnsafeRef<Thread<'a, 'ipl>>>;
/// The request lives beside the Thread so a peer's borrow never aliases a
/// mutable borrow of the Thread. Its link transfers between the CPU inboxes.
#[repr(C)]
struct ThreadStorage<'a, 'ipl> {
    thread: Thread<'a, 'ipl>,
    request: ControlRequest<'a, 'ipl>,
    port_wait: Wait<'a, 'ipl>,
    futex_wait: futex::Wait,
}

impl<'a, 'ipl> ThreadStorage<'a, 'ipl> {
    /// The Thread must be the first field of a live ThreadStorage.
    unsafe fn wait_address(thread: *mut Thread<'a, 'ipl>) -> *mut Wait<'a, 'ipl> {
        unsafe { &raw mut (*thread.cast::<Self>()).port_wait }
    }

    /// The wait must belong to a live ThreadStorage owned by the local CPU.
    unsafe fn from_wait(wait: *mut Wait<'a, 'ipl>) -> *mut Self {
        unsafe { wait.byte_sub(offset_of!(Self, port_wait)).cast() }
    }

    unsafe fn futex_address(thread: *mut Thread<'_, '_>) -> *mut futex::Wait {
        unsafe { &raw mut (*thread.cast::<Self>()).futex_wait }
    }

    unsafe fn from_futex(wait: *mut futex::Wait) -> *mut Self {
        unsafe { wait.byte_sub(offset_of!(Self, futex_wait)).cast() }
    }
}

struct ControlRequest<'a, 'ipl> {
    link: LinkedListAtomicLink,
    state: QSpinLock<RequestState<'a, 'ipl>, 2>,
}

struct RequestState<'a, 'ipl> {
    phase: ControlPhase<'a, 'ipl>,
    retired: Option<FrameRun<'a, 'ipl>>,
}

enum ControlPhase<'a, 'ipl> {
    Idle,
    Queued {
        sender: &'static PerCpu,
        target: ThreadRef<'a, 'ipl>,
        operation: ThreadOperation,
    },
    Running {
        sender: &'static PerCpu,
    },
    Replied(StatusCode),
}

intrusive_adapter!(ControlRequests<'a, 'ipl> =
    UnsafeRef<ControlRequest<'a, 'ipl>>: ControlRequest<'a, 'ipl> { link => LinkedListAtomicLink });

intrusive_adapter!(WindowRequests<'a, 'ipl> =
    UnsafeRef<ThreadRecord<'a, 'ipl>>: ThreadRecord<'a, 'ipl> { window_link => LinkedListAtomicLink });

impl<'a, 'ipl> ControlRequest<'a, 'ipl> {
    const fn new() -> Self {
        Self {
            link: LinkedListAtomicLink::new(),
            state: QSpinLock::new(RequestState {
                phase: ControlPhase::Idle,
                retired: None,
            }),
        }
    }

    /// The Thread must be the first field of a live ThreadStorage.
    unsafe fn address(thread: *mut Thread<'a, 'ipl>) -> *mut Self {
        unsafe { &raw mut (*thread.cast::<ThreadStorage<'a, 'ipl>>()).request }
    }

    /// The request pointer must come from address and its Thread must be live.
    unsafe fn thread(request: *mut Self) -> *mut Thread<'a, 'ipl> {
        unsafe {
            request
                .byte_sub(offset_of!(ThreadStorage<'a, 'ipl>, request))
                .cast()
        }
    }
}

struct InboxWork<'a, 'ipl> {
    starts: LinkedList<Threads<'a, 'ipl>>,
    controls: LinkedList<ControlRequests<'a, 'ipl>>,
    replies: LinkedList<ControlRequests<'a, 'ipl>>,
    windows: LinkedList<WindowRequests<'a, 'ipl>>,
}

impl InboxWork<'_, '_> {
    const fn new() -> Self {
        Self {
            starts: LinkedList::new(Threads::NEW),
            controls: LinkedList::new(ControlRequests::NEW),
            replies: LinkedList::new(ControlRequests::NEW),
            windows: LinkedList::new(WindowRequests::NEW),
        }
    }
}

struct Incoming<'a, 'ipl> {
    work: InboxWork<'a, 'ipl>,
    resources: Option<DispatchResources<'a, 'ipl>>,
}

#[derive(Clone, Copy)]
pub(super) struct DispatchResources<'a, 'ipl> {
    pub frames: &'a FrameAllocator<'ipl>,
}

// The list owns every linked Thread exclusively and transfers it by value
// under the inbox lock. UnsafeRef requires Sync even for this exclusive use.
unsafe impl Send for Incoming<'_, '_> {}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<Thread<'_, '_>>();
};

pub(crate) struct Inbox<'a, 'ipl> {
    pending: AtomicBool,
    incoming: QSpinLock<Incoming<'a, 'ipl>, 1>,
}

impl<'a, 'ipl> Inbox<'a, 'ipl> {
    pub const fn new() -> Self {
        Self {
            pending: AtomicBool::new(false),
            incoming: QSpinLock::new(Incoming {
                work: InboxWork::new(),
                resources: None,
            }),
        }
    }

    pub(super) fn await_resources(
        &self,
        context: &mut KernelContext<'_>,
    ) -> DispatchResources<'a, 'ipl> {
        irq::with_disabled(|| {
            loop {
                if self.pending.load(Ordering::Acquire)
                    && let Some(resources) = self
                        .incoming
                        .with(context, |incoming, _| incoming.resources)
                {
                    return resources;
                }
                interrupt::wait_for_interrupt();
            }
        })
    }

    fn drain(&self, context: &mut KernelContext<'_>) -> Option<InboxWork<'a, 'ipl>> {
        self.pending.load(Ordering::Acquire).then(|| {
            self.incoming.with(context, |incoming, _| {
                self.pending.store(false, Ordering::Release);
                core::mem::replace(&mut incoming.work, InboxWork::new())
            })
        })
    }

    fn inspect(
        &self,
        context: &mut KernelContext<'_>,
        thread: &ThreadRecord<'a, 'ipl>,
    ) -> Result<[u64; 3], StatusCode> {
        let result = thread.read_snapshot(context);
        if result == Err(StatusCode::PEER_CLOSED) {
            // Retirement drops its last scheduler reference before unlocking.
            self.incoming.with(context, |_, _| {});
        }
        result
    }

    // The receiver checks pending with external interrupts masked. If it
    // wakes before insertion, the inbox lock delays it until publication.
    fn notify(&self, target: &PerCpu) -> Result<(), SignalError> {
        if !self.pending.swap(true, Ordering::AcqRel)
            && let Err(error) = ipi::signal(target)
        {
            self.pending.store(false, Ordering::Release);
            return Err(error);
        }
        Ok(())
    }

    fn start(
        &self,
        context: &mut KernelContext<'_>,
        target: &PerCpu,
        resources: DispatchResources<'a, 'ipl>,
        objects: &mut ObjectSpace<'a, 'ipl>,
        handle: Handle,
    ) -> Result<(), StatusCode> {
        let mut signal_error = None;
        let result = self.incoming.with(context, |incoming, held| {
            let prepared = objects.access().prepare_start(held, handle, || {
                self.notify(target).map_err(|error| {
                    signal_error = Some(error);
                    signal_status(error)
                })
            })?;
            incoming.resources = Some(resources);
            incoming.work.starts.push_back(Scheduler::prepare(prepared));
            Ok(())
        });
        if let Some(error) = signal_error {
            crate::sys::logging::log!(error);
        }
        result
    }

    /// The caller's control page stays reserved until the reply returns.
    unsafe fn request(
        &self,
        context: &mut KernelContext<'_>,
        cpu: &PerCpu,
        sender: &'static PerCpu,
        request: *mut ControlRequest<'a, 'ipl>,
        target: &ThreadRef<'a, 'ipl>,
        operation: ThreadOperation,
    ) -> Result<(), StatusCode> {
        let mut signal_error = None;
        let result = self.incoming.with(context, |incoming, held| {
            let target = target.try_clone()?;
            let notify = if held.cpu().logical_id == cpu.logical_id {
                self.pending.store(true, Ordering::Release);
                Ok(())
            } else {
                self.notify(cpu)
            };
            if let Err(error) = notify {
                signal_error = Some(error);
                target.release(held, |_, _| {
                    unreachable!("CALLER LOST ITS THREAD CAPABILITY")
                });
                return Err(signal_status(error));
            }
            let request = unsafe { UnsafeRef::from_raw(request) };
            request.state.with(held, |state, _| {
                debug_assert!(matches!(state.phase, ControlPhase::Idle));
                debug_assert!(state.retired.is_none());
                state.phase = ControlPhase::Queued {
                    sender,
                    target,
                    operation,
                };
            });
            incoming.work.controls.push_back(request);
            Ok(())
        });
        if let Some(error) = signal_error {
            crate::sys::logging::log!(error);
        }
        result
    }

    fn reply(
        &self,
        context: &mut KernelContext<'_>,
        cpu: &PerCpu,
        request: UnsafeRef<ControlRequest<'a, 'ipl>>,
        status: StatusCode,
    ) {
        let signal = self.incoming.with(context, |incoming, held| {
            request.state.with(held, |state, _| {
                debug_assert!(matches!(state.phase, ControlPhase::Running { .. }));
                state.phase = ControlPhase::Replied(status);
            });
            incoming.work.replies.push_back(request);
            // A reply is irrevocable. Keep it pending even if SIGP fails.
            if self.pending.swap(true, Ordering::AcqRel) {
                Ok(())
            } else {
                ipi::signal(cpu)
            }
        });
        if let Err(error) = signal {
            crate::sys::logging::log!(error);
        }
    }

    pub(super) fn revoke_windows(
        &self,
        context: &mut KernelContext<'_>,
        cpu: &PerCpu,
        target: &ThreadRef<'a, 'ipl>,
    ) {
        let record = target.get();
        let mut signal_error = None;
        let result = self.incoming.with(context, |incoming, held| {
            record.window_request.with(held, |request, held| {
                if request.is_some() || record.active.load(Ordering::Acquire).is_null() {
                    return Ok(());
                }
                let retained = target.try_clone()?;
                if held.cpu().logical_id == cpu.logical_id {
                    self.pending.store(true, Ordering::Release);
                } else if let Err(error) = self.notify(cpu) {
                    signal_error = Some(error);
                    retained.release(held, |_, _| {
                        unreachable!("WINDOW REVOCATION LOST ITS THREAD REFERENCE")
                    });
                    return Ok(());
                }
                *request = Some(retained);
                // The retained Thread reference stays in the request until
                // the owner unlinks it from its inbox.
                incoming
                    .work
                    .windows
                    .push_back(unsafe { UnsafeRef::from_raw(record) });
                Ok::<_, PoolError>(())
            })
        });
        if let Some(error) = signal_error {
            crate::sys::logging::log!(error);
        }
        if let Err(error) = result {
            crate::sys::logging::log!(error);
        }
    }
}

fn signal_status(error: SignalError) -> StatusCode {
    match error.failure {
        SignalFailure::Busy { .. } => StatusCode::BUSY,
        SignalFailure::NotOperational => StatusCode::NOT_QUIESCENT,
        SignalFailure::StatusStored(_) => StatusCode::INTERNAL_FAILURE,
    }
}

type LocateInbox<'a, 'ipl> = fn(&'static PerCpu) -> Option<&'a Inbox<'a, 'ipl>>;

/// This dispatcher owns the Threads on one CPU. Interruption entry returns
/// to it before any operation touches the queues.
pub struct Scheduler<'a, 'ipl> {
    cpu: LogicalCpuId,
    resources: DispatchResources<'a, 'ipl>,
    local_inbox: Option<&'a Inbox<'a, 'ipl>>,
    locate_inbox: LocateInbox<'a, 'ipl>,
    ready: [LinkedList<Threads<'a, 'ipl>>; PRIORITIES],
    priorities: [u64; PRIORITIES / 64],
    waiting: RBTree<Replenishments<'a, 'ipl>>,
    stopped: LinkedList<Threads<'a, 'ipl>>,
    faulted: LinkedList<Threads<'a, 'ipl>>,
    control_waiters: LinkedList<Threads<'a, 'ipl>>,
    port_waiters: LinkedList<Threads<'a, 'ipl>>,
    futex_waiters: LinkedList<Threads<'a, 'ipl>>,
    faults_outstanding: usize,
    deadlines: RBTree<Deadlines<'a, 'ipl>>,
    controls_outstanding: usize,
    devices: device::Engine<'a, 'ipl>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Dispatch {
    pub thread: u64,
    pub event: Event,
    pub exhausted: bool,
    pub fault_status: Option<StatusCode>,
}

impl<'a, 'ipl> Scheduler<'a, 'ipl> {
    #[cfg(feature = "ipl-tests")]
    pub fn new(cpu: LogicalCpuId, frames: &'a FrameAllocator<'ipl>) -> Self {
        Self::with_inboxes(cpu, DispatchResources { frames }, |_| None)
    }

    fn with_inboxes(
        cpu: LogicalCpuId,
        resources: DispatchResources<'a, 'ipl>,
        locate_inbox: LocateInbox<'a, 'ipl>,
    ) -> Self {
        Self {
            cpu,
            resources,
            local_inbox: CPUS.online(cpu).and_then(locate_inbox),
            locate_inbox,
            ready: core::array::from_fn(|_| LinkedList::new(Threads::new())),
            priorities: [0; PRIORITIES / 64],
            waiting: RBTree::new(Replenishments::new()),
            stopped: LinkedList::new(Threads::new()),
            faulted: LinkedList::new(Threads::new()),
            control_waiters: LinkedList::new(Threads::new()),
            port_waiters: LinkedList::new(Threads::new()),
            futex_waiters: LinkedList::new(Threads::new()),
            faults_outstanding: 0,
            deadlines: RBTree::new(Deadlines::new()),
            controls_outstanding: 0,
            devices: device::Engine::new(),
        }
    }

    /// Transfer the complete initial execution domain to the scheduler. It
    /// releases the input domain if it cannot allocate the Thread.
    pub fn spawn(
        &mut self,
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        registers: user::Context,
        space: SpaceRef<'a, 'ipl>,
        objects: ObjectSpace<'a, 'ipl>,
        priority: u8,
        budget: BoundBudget<'a, 'ipl>,
    ) -> Result<u64, Error> {
        self.spawn_with_identity(
            context, pool, registers, space, objects, None, priority, budget,
        )
    }

    pub fn spawn_with_identity(
        &mut self,
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        registers: user::Context,
        space: SpaceRef<'a, 'ipl>,
        objects: ObjectSpace<'a, 'ipl>,
        identity: Option<ThreadRef<'a, 'ipl>>,
        priority: u8,
        budget: BoundBudget<'a, 'ipl>,
    ) -> Result<u64, Error> {
        if budget.cpu() != self.cpu || context.cpu().logical_id != self.cpu {
            budget.release(context);
            objects.destroy(context);
            space.close(context);
            return Err(Error::WrongCpu);
        }
        let incarnation = match pool.new_incarnation(context) {
            Ok(incarnation) => incarnation,
            Err(error) => {
                budget.release(context);
                objects.destroy(context);
                space.close(context);
                return Err(Error::Allocation(error));
            }
        };
        let control = match pool.allocate_page(context) {
            Ok(control) => control,
            Err(error) => {
                budget.release(context);
                objects.destroy(context);
                space.close(context);
                return Err(Error::Allocation(error));
            }
        };
        let art = match ArtContext::allocate(context, pool, space.dat()) {
            Ok(art) => art,
            Err(error) => {
                // `control` is reserved before ART storage. Release it on
                // every ART failure or a failed spawn permanently leaks a
                // frame from the caller's Pool.
                unsafe { control.release(context) };
                budget.release(context);
                objects.destroy(context);
                space.close(context);
                return Err(Error::Art(error));
            }
        };

        let thread = Self::initialize(
            control,
            identity,
            incarnation,
            registers,
            art,
            space,
            objects,
            priority,
            budget,
        );
        self.accept(context, thread);
        Ok(incarnation)
    }

    fn initialize(
        control: FrameRun<'a, 'ipl>,
        identity: Option<ThreadRef<'a, 'ipl>>,
        incarnation: u64,
        registers: user::Context,
        art: ArtContext<'a, 'ipl>,
        space: SpaceRef<'a, 'ipl>,
        objects: ObjectSpace<'a, 'ipl>,
        priority: u8,
        budget: BoundBudget<'a, 'ipl>,
    ) -> ThreadOwner<'a, 'ipl> {
        const {
            assert!(size_of::<ThreadStorage<'_, '_>>() <= PAGE_SIZE as usize);
            assert!(align_of::<ThreadStorage<'_, '_>>() <= PAGE_SIZE as usize);
        }
        let thread = control.virtual_range().start().get() as *mut ThreadStorage<'a, 'ipl>;
        let transfer_uses = identity
            .as_ref()
            .map(|identity| NonNull::from(&identity.get().ipc_transfer_uses));
        // The reserved page is exclusive and the Thread stays pinned while
        // any scheduler queue owns it.
        unsafe {
            thread.write(ThreadStorage {
                request: ControlRequest::new(),
                port_wait: Wait::new(transfer_uses),
                futex_wait: futex::Wait::new(),
                thread: Thread {
                    link: LinkedListLink::new(),
                    replenishment_link: RBTreeLink::new(),
                    deadline_link: RBTreeLink::new(),
                    queue: Cell::new(Queue::Detached),
                    control,
                    identity,
                    registers,
                    art,
                    space,
                    objects,
                    incarnation,
                    priority,
                    budget,
                    turn: QUANTUM.0,
                    unmap: None,
                    revocation: None,
                    fault: None,
                    fault_generation: 0,
                    port_wait: None,
                    kill_requests: LinkedList::new(ControlRequests::NEW),
                    futex_region: None,
                    wait_generation: 0,
                    deadline: Deadline::Infinite,
                    reply: None,
                    lent: None,
                    reply_generation: 0,
                    _pinned: PhantomPinned,
                },
            });
            Pin::new_unchecked(UnsafeRef::from_raw(thread.cast()))
        }
    }

    fn prepare(thread: PreparedThread<'a, 'ipl>) -> ThreadOwner<'a, 'ipl> {
        let PreparedThread {
            identity,
            control,
            registers,
            art,
            space,
            objects,
            priority,
            budget,
        } = thread;
        let incarnation = identity.get().incarnation;
        Self::initialize(
            control,
            Some(identity),
            incarnation,
            registers,
            art,
            space,
            objects,
            priority,
            budget,
        )
    }

    fn accept(&mut self, context: &mut KernelContext<'_>, thread: ThreadOwner<'a, 'ipl>) {
        // The detached owner retains the original allocation pointer. A
        // local controller may use that pointer again after unlinking it.
        unsafe {
            let pointer = UnsafeRef::into_raw(Pin::into_inner_unchecked(thread));
            if let Some(identity) = &(*pointer).identity {
                identity
                    .get()
                    .publish_scheduler(context, self.local_inbox, pointer, self.cpu);
            }
            (*pointer).publish_snapshot(context, ThreadState::Runnable);
            self.enqueue(Pin::new_unchecked(UnsafeRef::from_raw(pointer)), false);
        }
    }

    fn incoming(&self) -> bool {
        self.local_inbox
            .is_some_and(|inbox| inbox.pending.load(Ordering::Acquire))
    }

    pub fn wait_idle(&self, context: &KernelContext<'_>) {
        irq::with_disabled(|| {
            if !self.incoming()
                && !device::pending(context)
                && !context.cpu().wakes.pending()
                && context.cpu().signal_timers.deadline() == u64::MAX
            {
                interrupt::wait_for_interrupt();
            }
        });
    }

    fn service_inbox(&mut self, context: &mut KernelContext<'_>, timing: &TimingFacilities) {
        let Some(mut work) = self.local_inbox.and_then(|inbox| inbox.drain(context)) else {
            return;
        };
        while let Some(thread) = work.starts.pop_front() {
            self.accept(context, thread);
        }
        while let Some(request) = work.controls.pop_front() {
            let (target, operation) = request.state.with(context, |state, _| {
                let ControlPhase::Queued {
                    sender,
                    target,
                    operation,
                } = core::mem::replace(&mut state.phase, ControlPhase::Idle)
                else {
                    unreachable!("CONTROL REQUEST LINKED WITHOUT A TARGET");
                };
                state.phase = ControlPhase::Running { sender };
                (target, operation)
            });
            let thread = target.get().active.load(Ordering::Acquire);
            let request = if operation == ThreadOperation::Kill && !thread.is_null() {
                let Some(request) = (unsafe { self.kill_port_waiter(context, thread, request) })
                else {
                    target.release(context, |_, _| {});
                    continue;
                };
                request
            } else {
                request
            };
            let status = if thread.is_null() {
                StatusCode::PEER_CLOSED
            } else {
                self.apply_control(context, thread, operation, timing)
                    .err()
                    .unwrap_or(StatusCode::OK)
            };
            // Requests refer only to started Threads. Their configuration
            // already belongs to the scheduler or has been retired.
            target.release(context, |_, _| {});
            self.answer_control(context, request, status);
        }
        while let Some(reply) = work.replies.pop_front() {
            self.finish_control(context, reply);
        }
        while let Some(record) = work.windows.pop_front() {
            let retained = record
                .window_request
                .with(context, |request, _| request.take());
            // After removal, the owner alone can access the active Thread.
            let thread = record.active.load(Ordering::Acquire);
            drop(record);
            if let Some(retained) = retained {
                if let Some(thread) = unsafe { thread.as_mut() } {
                    thread.revoke_lent_windows(context);
                    thread.art.detach_revoked(context);
                }
                super::objects::close_thread(context, retained);
            }
        }
    }

    fn answer_control(
        &self,
        context: &mut KernelContext<'_>,
        request: UnsafeRef<ControlRequest<'a, 'ipl>>,
        status: StatusCode,
    ) {
        let sender = request.state.with(context, |state, _| {
            let ControlPhase::Running { sender } = state.phase else {
                unreachable!("CONTROL REPLY WITHOUT A RUNNING REQUEST");
            };
            sender
        });
        let inbox = (self.locate_inbox)(sender).unwrap();
        inbox.reply(context, sender, request, status);
    }

    /// The owning scheduler holds the target in its current queue.
    unsafe fn kill_port_waiter(
        &mut self,
        context: &mut KernelContext<'_>,
        thread: *mut Thread<'a, 'ipl>,
        request: UnsafeRef<ControlRequest<'a, 'ipl>>,
    ) -> Option<UnsafeRef<ControlRequest<'a, 'ipl>>> {
        let task = unsafe { &mut *thread };
        if !matches!(
            task.queue.get(),
            Queue::WaitingForPort | Queue::StoppedForPort
        ) {
            return Some(request);
        }
        let wait = unsafe { ThreadStorage::wait_address(thread) };
        if task.kill_requests.is_empty()
            && unsafe { task.cancel_port_wait(context, wait, self.resources.frames) }
        {
            return Some(request);
        }
        // Keep the wait linked until the receiver acknowledges withdrawal.
        // The control request pins its sender's reserved storage.
        unsafe { self.remove_deadline(thread) };
        task.kill_requests.push_back(request);
        task.publish_snapshot(context, ThreadState::Closing);
        None
    }

    fn finish_control(
        &mut self,
        context: &mut KernelContext<'_>,
        reply: UnsafeRef<ControlRequest<'a, 'ipl>>,
    ) {
        self.controls_outstanding -= 1;
        let (status, retired) = reply.state.with(context, |state, _| {
            let ControlPhase::Replied(status) =
                core::mem::replace(&mut state.phase, ControlPhase::Idle)
            else {
                unreachable!("CONTROL REPLY LINKED BEFORE COMPLETION");
            };
            (status, state.retired.take())
        });
        let request = UnsafeRef::into_raw(reply);
        if let Some(frame) = retired {
            unsafe { frame.release(context) };
            return;
        }
        // The original CPU still owns the caller in the wait list.
        unsafe {
            let thread = ControlRequest::thread(request);
            let owner = self
                .control_waiters
                .cursor_mut_from_ptr(thread)
                .remove()
                .unwrap();
            let thread = UnsafeRef::into_raw(Pin::into_inner_unchecked(owner));
            (*thread).registers.syscall_return(status, [0; 3]);
            let owner = Pin::new_unchecked(UnsafeRef::from_raw(thread));
            self.resume_wait(context, owner);
        }
    }

    fn finish_waits(&mut self, context: &mut KernelContext<'_>) {
        while let Some(entry) = context.cpu().wakes.pop(context) {
            // The wake entry pins the Thread until this CPU finishes its wait.
            unsafe {
                match (*entry).kind() {
                    wake::Kind::Port => self.finish_port_wait(context, Wait::from_wake(entry)),
                    wake::Kind::Futex => {
                        self.finish_futex_wait(context, futex::Wait::from_wake(entry))
                    }
                    wake::Kind::Lend => {
                        let end = LendWake::take(entry, context);
                        Self::finish_lend(context, end);
                    }
                }
            }
        }
    }

    fn finish_lend(context: &mut KernelContext<'_>, end: LendEnd<'a, 'ipl>) {
        let LendEnd {
            receiver,
            port,
            token,
        } = end;
        let thread = receiver.get().active.load(Ordering::Acquire);
        // Only the receiver's scheduler consumes this wake or changes ART.
        if let Some(thread) = unsafe { thread.as_mut() }
            && thread
                .lent
                .as_ref()
                .is_some_and(|lent| lent.port == port.get().incarnation() && lent.token == token)
        {
            let lent = thread.lent.take().unwrap();
            thread.art.detach_lent(context, lent.slots);
        }
        port.get().finish_lend(context, token);
        port.release(context, |_, _| {});
        super::objects::close_thread(context, receiver);
    }

    unsafe fn finish_port_wait(
        &mut self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait<'a, 'ipl>,
    ) {
        unsafe {
            let thread = ThreadStorage::from_wait(wait).cast::<Thread<'a, 'ipl>>();
            let fault = (*thread).queue.get() == Queue::Faulted;
            let queue = if fault {
                &mut self.faulted
            } else {
                &mut self.port_waiters
            };
            let owner = queue.cursor_mut_from_ptr(thread).remove().unwrap();
            let thread = UnsafeRef::into_raw(Pin::into_inner_unchecked(owner));
            self.remove_deadline(thread);
            let task = &mut *thread;
            let target = task.port_wait.take().unwrap();
            let result = target.queue().finish(context, wait, self.resources.frames);
            target
                .lineage()
                .unregister_use(context, &(*wait).revocation);
            if !task.kill_requests.is_empty() {
                target.release(context);
                let mut requests = core::mem::replace(
                    &mut task.kill_requests,
                    LinkedList::new(ControlRequests::NEW),
                );
                self.release(context, thread, ThreadExit::Killed);
                while let Some(request) = requests.pop_front() {
                    self.answer_control(context, request, StatusCode::OK);
                }
                return;
            }
            if fault {
                self.faults_outstanding -= 1;
                target.release(context);
                self.finish_fault(context, thread, result);
                return;
            }
            let receive = (*wait).record_receive.take();
            let result = match (target, result) {
                (
                    WaitTarget::Port(port, lineage),
                    Ok(delivery @ (Delivery::Call { .. } | Delivery::Fault { .. })),
                ) => task.receive_call(context, port, lineage, delivery),
                (WaitTarget::Port(port, lineage), Ok(Delivery::CallRecord { token })) => {
                    match receive {
                        Some(receive) => {
                            task.receive_record_call(context, port, lineage, token, receive)
                        }
                        None => task.reject_record_call(context, port, lineage, token),
                    }
                }
                (target @ WaitTarget::Signal(..), result) => {
                    target.release(context);
                    result.map(signal_words)
                }
                (target, result) => {
                    target.release(context);
                    result
                }
            };
            task.return_port(result);
            self.resume_wait(context, Pin::new_unchecked(UnsafeRef::from_raw(thread)));
        }
    }

    unsafe fn finish_futex_wait(
        &mut self,
        context: &mut KernelContext<'_>,
        wait: *mut futex::Wait,
    ) {
        unsafe {
            let thread = ThreadStorage::from_futex(wait).cast::<Thread<'a, 'ipl>>();
            let owner = self
                .futex_waiters
                .cursor_mut_from_ptr(thread)
                .remove()
                .unwrap();
            let thread = UnsafeRef::into_raw(Pin::into_inner_unchecked(owner));
            let task = &mut *thread;
            let (region, lineage) = task.futex_region.take().unwrap();
            let status = region.get().futexes.finish(context, wait);
            lineage.unregister_use(context, &(*wait).revocation);
            region.release(context, |_, _| {});
            lineage.release(context);
            task.registers.syscall_return(status, [0; 3]);
            self.resume_wait(context, Pin::new_unchecked(UnsafeRef::from_raw(thread)));
        }
    }

    /// The Port released its claim and the owning CPU unlinked the Thread.
    unsafe fn finish_fault(
        &mut self,
        context: &mut KernelContext<'_>,
        thread: *mut Thread<'a, 'ipl>,
        result: ResultWords,
    ) {
        let task = unsafe { &mut *thread };
        match result {
            Ok(Delivery::FaultReply(Resolution::Terminate)) => {
                unsafe { self.release(context, thread, ThreadExit::FaultTerminated) };
            }
            Ok(Delivery::FaultReply(Resolution::Resume(edits))) => {
                task.registers.edit_fault_context(edits);
                task.fault = None;
                task.publish_fault(context, StatusCode::OK);
                let owner = unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) };
                self.resume_wait(context, owner);
            }
            Ok(Delivery::FaultReply(Resolution::LeaveStopped)) | Err(_) => {
                let status = result.err().unwrap_or(StatusCode::FAULT);
                task.publish_fault(context, status);
                self.faulted
                    .push_back(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) });
            }
            _ => unreachable!("FAULT WAIT COMPLETED WITHOUT A FAULT RESULT"),
        }
    }

    fn next_deadline(&self) -> Option<u64> {
        let Deadline::At(ticks) = self.deadlines.front().get()?.deadline else {
            unreachable!("DEADLINE TREE CONTAINS AN UNTIMED WAIT");
        };
        Some(ticks.0)
    }

    fn expire_port_waits(&mut self, context: &mut KernelContext<'_>, now: TodTicks) {
        while self
            .next_deadline()
            .is_some_and(|deadline| deadline <= now.0)
        {
            let owner = self.deadlines.front_mut().remove().unwrap();
            let thread = unsafe { UnsafeRef::into_raw(Pin::into_inner_unchecked(owner)) };
            let port = unsafe { (*thread).port_wait.as_ref() }.unwrap();
            unsafe {
                port.queue()
                    .expire(context, ThreadStorage::wait_address(thread), now)
            };
        }
    }

    /// Only the scheduler that owns this parked Thread can unlink its timer.
    unsafe fn remove_deadline(&mut self, thread: *mut Thread<'a, 'ipl>) {
        if unsafe { (*thread).deadline_link.is_linked() } {
            unsafe { self.deadlines.cursor_mut_from_ptr(thread) }
                .remove()
                .unwrap();
        }
    }

    fn resume_wait(&mut self, context: &mut KernelContext<'_>, owner: ThreadOwner<'a, 'ipl>) {
        if matches!(
            owner.queue.get(),
            Queue::StoppedForControl | Queue::StoppedForPort | Queue::StoppedForFutex
        ) {
            owner.queue.set(Queue::Stopped);
            owner.publish_snapshot(context, ThreadState::Stopped);
            self.stopped.push_back(owner);
        } else if owner.budget.available() == 0 {
            owner.publish_snapshot(context, ThreadState::BudgetDeferred);
            self.defer(owner);
        } else {
            owner.publish_snapshot(context, ThreadState::Runnable);
            self.enqueue(owner, false);
        }
    }

    pub fn step(
        &mut self,
        context: &mut KernelContext<'_>,
        timing: &TimingFacilities,
    ) -> Result<Option<Dispatch>, Error> {
        if self.cpu != context.cpu().logical_id {
            return Err(Error::WrongCpu);
        }
        loop {
            self.service_inbox(context, timing);
            let lineage_pending = self.resources.frames.reclaim_lineage_batch(context);
            let revocation_pending = self.resources.frames.service_revocation(context);
            let now = MONOTONIC_CLOCK
                .elapsed_ticks(timing)
                .map_err(Error::Clock)?
                .0;
            self.devices.service(context, timing, now);
            let signal_timers = &context.cpu().signal_timers;
            let signal_deadline = signal_timers.deadline();
            if signal_deadline <= now {
                signal_timers.fire(context, self.resources.frames, TodTicks(now), timing);
                continue;
            }
            if self.next_deadline().is_some_and(|deadline| deadline <= now) {
                self.expire_port_waits(context, TodTicks(now));
                self.finish_waits(context);
                continue;
            }
            if context.cpu().wakes.pending() {
                self.finish_waits(context);
                continue;
            }
            let mut replenished = false;
            loop {
                let mut first = self.waiting.front_mut();
                if first
                    .get()
                    .is_none_or(|thread| thread.budget.eligible_at() > now)
                {
                    break;
                }
                let thread = first.remove().unwrap();
                thread.publish_snapshot(context, ThreadState::Runnable);
                self.enqueue(thread, false);
                replenished = true;
            }
            if replenished {
                // Ready work may have accumulated while unlinking the batch.
                // Base the slice on a fresh sample and admit any newly due peers.
                continue;
            }
            if let Some(thread) = self.dequeue() {
                if let Some(dispatch) =
                    self.run_thread(context, now, thread, timing, signal_deadline)?
                {
                    return Ok(Some(dispatch));
                }
                continue;
            }
            if lineage_pending {
                continue;
            }
            let mut delay = self
                .waiting
                .front()
                .get()
                .map(|thread| thread.budget.eligible_at() - now);
            if let Some(deadline) = self.next_deadline() {
                let ticks = deadline - now;
                delay = Some(delay.map_or(ticks, |delay| delay.min(ticks)));
            }
            if let Some(deadline) = self.devices.deadline() {
                let ticks = deadline.saturating_sub(now);
                delay = Some(delay.map_or(ticks, |delay| delay.min(ticks)));
            }
            if signal_deadline != u64::MAX {
                let ticks = signal_deadline - now;
                delay = Some(delay.map_or(ticks, |delay| delay.min(ticks)));
            }
            if revocation_pending
                || self.controls_outstanding != 0
                || !self.port_waiters.is_empty()
                || !self.futex_waiters.is_empty()
                || self.faults_outstanding != 0
            {
                // A bounded periodic wakeup recovers a reply whose external
                // call failed. Normal completion wakes the CPU by SIGP.
                const REPLY_POLL: TodTicks = TodTicks::from_ns_ceil(1_000_000).unwrap();
                delay = Some(delay.map_or(REPLY_POLL.0, |delay| delay.min(REPLY_POLL.0)));
            }
            let Some(delay) = delay else {
                return Ok(None);
            };
            irq::with_disabled(|| {
                if self.incoming()
                    || device::pending(context)
                    || context.cpu().wakes.pending()
                    || signal_timers.deadline() < signal_deadline
                {
                    return Ok(());
                }
                TimerInterrupt::wait(context, TodTicks(delay.min(i64::MAX as u64)))
                    .map_err(Error::IdleTimer)
            })?;
        }
    }

    fn run_thread(
        &mut self,
        context: &mut KernelContext<'_>,
        now: u64,
        thread: ThreadOwner<'a, 'ipl>,
        timing: &TimingFacilities,
        signal_deadline: u64,
    ) -> Result<Option<Dispatch>, Error> {
        // The dequeued owner is sole. Its stable address outlives dispatch.
        let thread = unsafe { UnsafeRef::into_raw(Pin::into_inner_unchecked(thread)) };
        let task = unsafe { &mut *thread };
        task.queue.set(Queue::Detached);
        task.budget.replenish(now);
        let next_replenishment = self
            .waiting
            .front()
            .get()
            .map_or(u64::MAX, |waiting| waiting.budget.eligible_at() - now);
        let slice = task
            .budget
            .available()
            .min(task.turn)
            .min(next_replenishment)
            .min(
                self.next_deadline()
                    .map_or(u64::MAX, |deadline| deadline - now),
            )
            .min(signal_deadline - now)
            .min(task.budget.deadline() - now);
        if slice == 0 {
            task.publish_snapshot(context, ThreadState::BudgetDeferred);
            self.defer(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) });
            return Ok(None);
        }
        let charge = |remaining: i64| (i128::from(slice) - i128::from(remaining)).max(0) as u64;
        let continuing_operation = task.unmap.is_some() || task.revocation.is_some();
        let outcome = irq::with_disabled(|| {
            if let Some(pending) = &task.revocation {
                let before = TimerInterrupt::store_cpu_timer();
                let elapsed = || {
                    before
                        .wrapping_sub(TimerInterrupt::store_cpu_timer())
                        .max(0) as u64
                };
                for _ in 0..REVOCATION_BATCH {
                    match pending.work.step(context) {
                        RevocationStep::Progress => {}
                        RevocationStep::Pending => break,
                        RevocationStep::Complete => {
                            let pending = task.revocation.take().unwrap();
                            let status = pending
                                .close
                                .map(|handle| task.objects.access().close(context, handle))
                                .unwrap_or(Ok(()))
                                .err()
                                .unwrap_or(StatusCode::OK);
                            task.registers.syscall_return(status, [0; 3]);
                            break;
                        }
                    }
                    if elapsed() >= slice {
                        break;
                    }
                }
                return Ok((Event::Yield, elapsed()));
            }
            if let Some(unmap) = &mut task.unmap {
                // Sample the running hardware counter without installing a
                // timer owner, since a DAT step must finish its invalidations.
                let before = TimerInterrupt::store_cpu_timer();
                let elapsed = || {
                    before
                        .wrapping_sub(TimerInterrupt::store_cpu_timer())
                        .max(0) as u64
                };
                let result = task
                    .objects
                    .access()
                    .managed_space(unmap.handle)
                    .and_then(|space| {
                        space
                            .unmap_batch(context, &mut unmap.cursor, || elapsed() >= slice)
                            .map_err(StatusCode::from)
                    });
                match result {
                    Ok(None) => {}
                    Ok(Some(removed)) => {
                        task.unmap = None;
                        task.registers
                            .syscall_return(StatusCode::OK, [removed, 0, 0]);
                    }
                    Err(status) => {
                        task.unmap = None;
                        task.registers.syscall_return(status, [0; 3]);
                    }
                }
                return Ok((Event::Interrupted, elapsed()));
            }
            let cpu = context.cpu();
            let registers = core::ptr::from_mut(&mut task.registers);
            let art = core::ptr::from_mut(&mut task.art);
            let run = syscall::with_user_art(
                context,
                task.space.get(),
                core::ptr::from_mut(&mut task.objects),
                art,
                task.identity
                    .as_ref()
                    .map(crate::sys::objects::PublishedThread::from_ref),
                || unsafe { user::Context::run_raw(registers, cpu, art, TodTicks(slice)) },
            )
            .map_err(Error::Activation)?
            .map_err(Error::Dispatch)?;
            if let Event::SpaceUnmap { handle, range } = run.event {
                match task
                    .objects
                    .access()
                    .managed_space(handle)
                    .and_then(|space| space.begin_unmap(range).map_err(StatusCode::from))
                {
                    Ok(cursor) => task.unmap = Some(PendingUnmap { handle, cursor }),
                    Err(status) => task.registers.syscall_return(status, [0; 3]),
                }
                return Ok((
                    Event::Interrupted,
                    charge(TimerInterrupt::store_cpu_timer()),
                ));
            }
            if let Event::Capability { handle, close } = run.event {
                let mut objects = task.objects.access();
                let status = match objects.revoke(context, handle, close) {
                    Ok(Some(work)) => {
                        task.revocation = Some(PendingRevocation {
                            work,
                            close: close.then_some(handle),
                        });
                        StatusCode::OK
                    }
                    Ok(None) if close => objects
                        .close(context, handle)
                        .err()
                        .unwrap_or(StatusCode::OK),
                    Ok(None) => StatusCode::OK,
                    Err(status) => status,
                };
                task.registers.syscall_return(status, [0; 3]);
                return Ok((Event::Yield, charge(TimerInterrupt::store_cpu_timer())));
            }
            if let Event::Device { handle, operation } = run.event {
                let request = device::Request {
                    objects: task.objects.access(),
                    space: task.space.get(),
                    handle,
                    operation,
                };
                match self.devices.request(context, timing, now, request) {
                    Ok(values) => task.registers.syscall_return(StatusCode::OK, values),
                    Err(status) => task.registers.syscall_return(status, [0; 3]),
                }
                return Ok((Event::Interrupted, charge(TimerInterrupt::store_cpu_timer())));
            }
            if let Event::Port { handle, operation } = run.event {
                let wait = unsafe { ThreadStorage::wait_address(thread) };
                let event = match unsafe { task.port(context, wait, handle, operation, timing) } {
                    Ok(None) => run.event,
                    Ok(Some(delivery)) => {
                        task.return_port(Ok(delivery));
                        Event::Interrupted
                    }
                    Err(status) => {
                        task.return_port(Err(status));
                        Event::Interrupted
                    }
                };
                return Ok((event, charge(TimerInterrupt::store_cpu_timer())));
            }
            if let Event::FutexWait {
                handle,
                offset,
                expected,
            } = run.event
            {
                let wait = unsafe { ThreadStorage::futex_address(thread) };
                let event =
                    match unsafe { task.futex_wait(context, wait, handle, offset, expected) } {
                        Ok(()) => run.event,
                        Err(status) => {
                            task.registers.syscall_return(status, [0; 3]);
                            Event::Interrupted
                        }
                    };
                return Ok((event, charge(TimerInterrupt::store_cpu_timer())));
            }
            let Event::ThreadControl { handle, operation } = run.event else {
                return Ok((run.event, charge(run.remaining)));
            };
            let (status, values) = match self.control(
                context,
                &mut task.objects,
                thread,
                handle,
                operation,
                timing,
            ) {
                Ok(Some(values)) => (StatusCode::OK, values),
                Ok(None) => return Ok((run.event, charge(TimerInterrupt::store_cpu_timer()))),
                Err(status) => (status, [0; 3]),
            };
            task.registers.syscall_return(status, values);
            let event = match operation {
                ThreadOperation::Start
                | ThreadOperation::Resume
                | ThreadOperation::SetPriority(_)
                    if status.is_success() =>
                {
                    Event::Yield
                }
                _ => Event::Interrupted,
            };
            // User return masks timer delivery but leaves the counter
            // running. No other handler can reprogram it in this scope.
            Ok((event, charge(TimerInterrupt::store_cpu_timer())))
        });
        let (event, consumed) = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                self.enqueue(
                    unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) },
                    true,
                );
                return Err(error);
            }
        };
        if continuing_operation {
            // Dispatch runs with initialized external handlers. Admit pending
            // interruptions before step() services its inbox and picks work.
            unsafe { irq::with_external_enabled(|| {}) };
        }
        task.budget.charge(consumed);
        task.turn = task.turn.saturating_sub(consumed);
        let exhausted = task.budget.available() == 0;
        let mut dispatch = Dispatch {
            thread: task.incarnation,
            event,
            exhausted,
            fault_status: None,
        };
        match event {
            Event::Port { .. } => {
                task.queue.set(Queue::WaitingForPort);
                if exhausted || task.turn == 0 {
                    task.turn = QUANTUM.0;
                }
                if matches!(task.deadline, Deadline::At(_)) {
                    // Both lists borrow different links in the stable control
                    // page. The owning CPU unlinks both before mutating Thread.
                    self.deadlines
                        .insert(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) });
                }
                task.publish_snapshot(context, ThreadState::WaitingForPort);
                self.port_waiters
                    .push_back(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) });
            }
            Event::FutexWait { .. } => {
                task.queue.set(Queue::WaitingForFutex);
                if exhausted || task.turn == 0 {
                    task.turn = QUANTUM.0;
                }
                task.publish_snapshot(context, ThreadState::WaitingForFutex);
                self.futex_waiters
                    .push_back(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) });
            }
            Event::ThreadControl { .. } => {
                task.queue.set(Queue::WaitingForControl);
                if exhausted || task.turn == 0 {
                    task.turn = QUANTUM.0;
                }
                task.publish_snapshot(context, ThreadState::WaitingForControl);
                self.controls_outstanding += 1;
                self.control_waiters
                    .push_back(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) });
            }
            Event::Exit(code) => unsafe { self.release(context, thread, ThreadExit::Exited(code)) },
            Event::Fault(fault) => {
                task.queue.set(Queue::Faulted);
                if exhausted || task.turn == 0 {
                    task.turn = QUANTUM.0;
                }
                task.fault = Some(fault);
                task.publish_snapshot(context, ThreadState::Faulted);
                let wait = unsafe { ThreadStorage::wait_address(thread) };
                let status = unsafe { task.call_fault(context, wait, fault, timing) }
                    .err()
                    .unwrap_or(StatusCode::WOULD_BLOCK);
                if status == StatusCode::WOULD_BLOCK {
                    self.faults_outstanding += 1;
                } else {
                    task.publish_fault(context, status);
                }
                dispatch.fault_status = Some(status);
                self.faulted
                    .push_back(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) });
            }
            _ => {
                let round_robin = task.turn == 0 || exhausted || event == Event::Yield;
                if round_robin {
                    task.turn = QUANTUM.0;
                }
                task.publish_snapshot(
                    context,
                    if exhausted {
                        ThreadState::BudgetDeferred
                    } else {
                        ThreadState::Runnable
                    },
                );
                let owner = unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) };
                if exhausted {
                    self.defer(owner);
                } else {
                    self.enqueue(owner, !round_robin);
                }
            }
        }
        Ok(Some(dispatch))
    }

    fn control(
        &mut self,
        context: &mut KernelContext<'_>,
        objects: &mut ObjectSpace<'a, 'ipl>,
        caller: *mut Thread<'a, 'ipl>,
        handle: Handle,
        operation: ThreadOperation,
        timing: &TimingFacilities,
    ) -> Result<Option<[u64; 3]>, StatusCode> {
        let rights = if matches!(
            operation,
            ThreadOperation::ReadRegisters | ThreadOperation::ReadWait
        ) {
            Rights::QUERY
        } else {
            Rights::MANAGE
        };
        let mut access = objects.access();
        let reference = access.thread_authority(handle, rights)?;
        let record = reference.get();
        if operation == ThreadOperation::ReadWait {
            let generation = record.wait_generation(context)?;
            return Ok(Some([generation, 0, 0]));
        }
        if let Some(cpu) = record.cpu(context).filter(|&cpu| cpu != self.cpu) {
            let target = CPUS.online(cpu).ok_or(StatusCode::NOT_QUIESCENT)?;
            let inbox = (self.locate_inbox)(target).ok_or(StatusCode::UNSUPPORTED)?;
            match operation {
                ThreadOperation::Start => {
                    if !target.facilities.has(Facility::Vector) {
                        return Err(StatusCode::UNSUPPORTED);
                    }
                    drop(access);
                    inbox.start(context, target, self.resources, objects, handle)?;
                }
                ThreadOperation::ReadRegisters => return inbox.inspect(context, record).map(Some),
                _ if record.configured(context) => {
                    return Self::control_inactive(context, &mut access, handle, operation)
                        .map(Some);
                }
                _ => {
                    inbox.inspect(context, record)?;
                    let sender = CPUS.online(self.cpu).ok_or(StatusCode::NOT_QUIESCENT)?;
                    unsafe {
                        inbox.request(
                            context,
                            target,
                            sender,
                            ControlRequest::address(caller),
                            reference,
                            operation,
                        )?;
                    }
                    return Ok(None);
                }
            }
        } else if operation == ThreadOperation::Start {
            let prepared = access.prepare_start(context, handle, || Ok(()))?;
            self.accept(context, Self::prepare(prepared));
        } else {
            let target = record.active.load(Ordering::Acquire);
            if target.is_null() {
                return Self::control_inactive(context, &mut access, handle, operation).map(Some);
            }
            if target == caller {
                return Err(StatusCode::BUSY);
            }
            if operation == ThreadOperation::Kill
                && matches!(
                    unsafe { (*target).queue.get() },
                    Queue::WaitingForPort | Queue::StoppedForPort
                )
                && let Some(inbox) = self.local_inbox
            {
                let cpu = CPUS.online(self.cpu).ok_or(StatusCode::NOT_QUIESCENT)?;
                unsafe {
                    inbox.request(
                        context,
                        cpu,
                        cpu,
                        ControlRequest::address(caller),
                        reference,
                        operation,
                    )?;
                }
                return Ok(None);
            }
            return self
                .apply_control(context, target, operation, timing)
                .map(Some);
        }
        Ok(Some([0; 3]))
    }

    fn control_inactive(
        context: &mut KernelContext<'_>,
        objects: &mut ObjectAccess<'_, 'a, 'ipl>,
        handle: Handle,
        operation: ThreadOperation,
    ) -> Result<[u64; 3], StatusCode> {
        match operation {
            ThreadOperation::ReadRegisters => objects
                .thread_authority(handle, Rights::QUERY)?
                .get()
                .inspect_configuration(context),
            ThreadOperation::Kill => objects.kill_before_start(context, handle).map(|()| [0; 3]),
            ThreadOperation::SetPriority(priority) => objects
                .set_initial_priority(context, handle, priority)
                .map(|()| [0; 3]),
            _ => Err(objects
                .thread_authority(handle, Rights::MANAGE)?
                .get()
                .inactive_status(context)),
        }
    }

    fn apply_control(
        &mut self,
        context: &mut KernelContext<'_>,
        target: *mut Thread<'a, 'ipl>,
        operation: ThreadOperation,
        timing: &TimingFacilities,
    ) -> Result<[u64; 3], StatusCode> {
        // Only the scheduler that owns the target calls this method. A
        // running Thread returns through dispatch before queue changes.
        let (queue, priority) = unsafe { ((*target).queue.get(), usize::from((*target).priority)) };
        let closing = unsafe { !(*target).kill_requests.is_empty() };
        if operation == ThreadOperation::ReadRegisters {
            let state = if closing {
                ThreadState::Closing
            } else {
                match queue {
                    Queue::Ready => ThreadState::Runnable,
                    Queue::Deferred => ThreadState::BudgetDeferred,
                    Queue::Stopped
                    | Queue::StoppedForControl
                    | Queue::StoppedForPort
                    | Queue::StoppedForFutex => ThreadState::Stopped,
                    Queue::Faulted => ThreadState::Faulted,
                    Queue::WaitingForControl => ThreadState::WaitingForControl,
                    Queue::WaitingForPort => ThreadState::WaitingForPort,
                    Queue::WaitingForFutex => ThreadState::WaitingForFutex,
                    Queue::Detached => return Err(StatusCode::BUSY),
                }
            };
            let [instruction, stack] = unsafe { (*target).registers.instruction_and_stack() };
            return Ok([state as u64, instruction, stack]);
        }
        if closing {
            return Err(StatusCode::NOT_QUIESCENT);
        }
        if matches!(
            queue,
            Queue::WaitingForControl
                | Queue::StoppedForControl
                | Queue::WaitingForPort
                | Queue::StoppedForPort
                | Queue::WaitingForFutex
                | Queue::StoppedForFutex
        ) {
            return self
                .control_waiter(context, target, operation, timing)
                .map(|()| [0; 3]);
        }
        if let ThreadOperation::SetPriority(new) = operation {
            // A local scheduler can only reach this branch with the target
            // detached from execution. The Queue state controls relinking.
            if !unsafe { (*target).budget.permits_priority(new) } {
                return Err(StatusCode::MISSING_RIGHT);
            }
            if usize::from(new) == priority {
                return Ok([0; 3]);
            }
        }
        match (operation, queue) {
            (
                _,
                Queue::Detached
                | Queue::WaitingForControl
                | Queue::StoppedForControl
                | Queue::WaitingForPort
                | Queue::StoppedForPort
                | Queue::WaitingForFutex
                | Queue::StoppedForFutex,
            ) => {
                return Err(StatusCode::BUSY);
            }
            (ThreadOperation::Stop, Queue::Stopped) => return Ok([0; 3]),
            (ThreadOperation::Stop, Queue::Ready | Queue::Deferred)
            | (ThreadOperation::Resume, Queue::Stopped)
            | (ThreadOperation::Kill | ThreadOperation::SetPriority(_), _) => {}
            _ => return Err(StatusCode::NOT_QUIESCENT),
        }
        // Queue records are written together with insertion and identify
        // the exact intrusive list containing the pinned pointer.
        let owner = unsafe {
            match queue {
                Queue::Ready => self.ready[priority].cursor_mut_from_ptr(target).remove(),
                Queue::Deferred => self.waiting.cursor_mut_from_ptr(target).remove(),
                Queue::Stopped => self.stopped.cursor_mut_from_ptr(target).remove(),
                Queue::Faulted => self.faulted.cursor_mut_from_ptr(target).remove(),
                Queue::Detached
                | Queue::WaitingForControl
                | Queue::StoppedForControl
                | Queue::WaitingForPort
                | Queue::StoppedForPort
                | Queue::WaitingForFutex
                | Queue::StoppedForFutex => {
                    unreachable!()
                }
            }
        }
        .unwrap();
        if queue == Queue::Ready && self.ready[priority].is_empty() {
            self.priorities[priority / 64] &= !(1 << (priority % 64));
        }
        match operation {
            ThreadOperation::Stop => {
                if let Some(pending) = &owner.revocation {
                    pending.work.orphan(context);
                }
                owner.queue.set(Queue::Stopped);
                owner.publish_snapshot(context, ThreadState::Stopped);
                self.stopped.push_back(owner);
            }
            ThreadOperation::Resume => {
                owner.publish_snapshot(context, ThreadState::Runnable);
                self.enqueue(owner, false);
            }
            ThreadOperation::Kill => {
                let target = unsafe { UnsafeRef::into_raw(Pin::into_inner_unchecked(owner)) };
                unsafe { self.release(context, target, ThreadExit::Killed) };
            }
            ThreadOperation::SetPriority(new) => {
                let target = unsafe { UnsafeRef::into_raw(Pin::into_inner_unchecked(owner)) };
                unsafe { (*target).priority = new };
                let owner = unsafe { Pin::new_unchecked(UnsafeRef::from_raw(target)) };
                match queue {
                    Queue::Ready => self.enqueue(owner, false),
                    Queue::Deferred => self.defer(owner),
                    Queue::Stopped => self.stopped.push_back(owner),
                    Queue::Faulted => self.faulted.push_back(owner),
                    Queue::Detached
                    | Queue::WaitingForControl
                    | Queue::StoppedForControl
                    | Queue::WaitingForPort
                    | Queue::StoppedForPort
                    | Queue::WaitingForFutex
                    | Queue::StoppedForFutex => {
                        unreachable!()
                    }
                }
            }
            ThreadOperation::Start
            | ThreadOperation::ReadRegisters
            | ThreadOperation::ReadWait
            | ThreadOperation::CancelWait(_) => unreachable!(),
        }
        Ok([0; 3])
    }

    fn control_waiter(
        &mut self,
        context: &mut KernelContext<'_>,
        target: *mut Thread<'a, 'ipl>,
        operation: ThreadOperation,
        timing: &TimingFacilities,
    ) -> Result<(), StatusCode> {
        let thread = unsafe { &*target };
        let (waiting, stopped, state, waiters) = match thread.queue.get() {
            Queue::WaitingForPort | Queue::StoppedForPort => (
                Queue::WaitingForPort,
                Queue::StoppedForPort,
                ThreadState::WaitingForPort,
                &mut self.port_waiters,
            ),
            Queue::WaitingForFutex | Queue::StoppedForFutex => (
                Queue::WaitingForFutex,
                Queue::StoppedForFutex,
                ThreadState::WaitingForFutex,
                &mut self.futex_waiters,
            ),
            Queue::WaitingForControl | Queue::StoppedForControl => (
                Queue::WaitingForControl,
                Queue::StoppedForControl,
                ThreadState::WaitingForControl,
                &mut self.control_waiters,
            ),
            _ => unreachable!("THREAD IS NOT PARKED ON AN OPERATION"),
        };
        match operation {
            ThreadOperation::Stop => {
                thread.queue.set(stopped);
                thread.publish_snapshot(context, ThreadState::Stopped);
            }
            ThreadOperation::Resume if thread.queue.get() == stopped => {
                thread.queue.set(waiting);
                thread.publish_snapshot(context, state);
            }
            ThreadOperation::SetPriority(priority) if thread.budget.permits_priority(priority) => {
                // The priority change does not affect the active wait's list.
                unsafe { (*target).priority = priority };
            }
            ThreadOperation::SetPriority(_) => return Err(StatusCode::MISSING_RIGHT),
            ThreadOperation::CancelWait(generation)
                if waiting == Queue::WaitingForPort && thread.wait_generation == generation =>
            {
                let port = thread.port_wait.as_ref().unwrap();
                let wait = unsafe { ThreadStorage::wait_address(target) };
                unsafe { port.queue().interrupt(context, wait, timing) }?;
            }
            ThreadOperation::Kill => {
                let owner = unsafe { waiters.cursor_mut_from_ptr(target).remove() }.unwrap();
                let target = unsafe { UnsafeRef::into_raw(Pin::into_inner_unchecked(owner)) };
                unsafe { self.remove_deadline(target) };
                unsafe { self.release(context, target, ThreadExit::Killed) };
            }
            _ => return Err(StatusCode::NOT_QUIESCENT),
        }
        Ok(())
    }

    fn enqueue(&mut self, thread: ThreadOwner<'a, 'ipl>, front: bool) {
        let priority = usize::from(thread.priority);
        thread.queue.set(Queue::Ready);
        self.priorities[priority / 64] |= 1 << (priority % 64);
        if front {
            self.ready[priority].push_front(thread);
        } else {
            self.ready[priority].push_back(thread);
        }
    }

    fn dequeue(&mut self) -> Option<ThreadOwner<'a, 'ipl>> {
        let word = self.priorities.iter().rposition(|&word| word != 0)?;
        let bit = 63 - self.priorities[word].leading_zeros() as usize;
        let queue = &mut self.ready[word * 64 + bit];
        let thread = queue.pop_front();
        if queue.is_empty() {
            self.priorities[word] &= !(1 << bit);
        }
        thread
    }

    fn defer(&mut self, thread: ThreadOwner<'a, 'ipl>) {
        // Budget state stays fixed while it supplies the tree key.
        thread.queue.set(Queue::Deferred);
        self.waiting.insert(thread);
    }

    #[cfg(feature = "ipl-tests")]
    pub fn destroy(mut self, context: &mut KernelContext<'_>) {
        while let Some(thread) = self
            .dequeue()
            .or_else(|| self.waiting.front_mut().remove())
            .or_else(|| self.faulted.pop_front())
            .or_else(|| self.stopped.pop_front())
            .or_else(|| self.port_waiters.pop_front())
            .or_else(|| self.futex_waiters.pop_front())
        {
            unsafe {
                let thread = UnsafeRef::into_raw(Pin::into_inner_unchecked(thread));
                self.remove_deadline(thread);
                self.release(context, thread, ThreadExit::Killed);
            }
        }
    }

    #[cfg(feature = "ipl-tests")]
    pub fn fault(&self, incarnation: u64) -> Option<(u32, u64)> {
        self.faulted
            .iter()
            .find(|thread| thread.incarnation == incarnation)
            .and_then(|thread| thread.fault.as_ref())
            .map(|fault| (fault.interruption, fault.saved_address))
    }

    /// The Thread is detached and no CPU still references its execution domain.
    unsafe fn release(
        &mut self,
        context: &mut KernelContext<'_>,
        thread: *mut Thread<'a, 'ipl>,
        outcome: ThreadExit,
    ) {
        let request = unsafe { ControlRequest::address(thread) };
        let wait = unsafe { ThreadStorage::wait_address(thread) };
        unsafe {
            if (*thread).port_wait.is_some() {
                assert!(
                    (*thread).cancel_port_wait(context, wait, self.resources.frames),
                    "THREAD RETIRED BEFORE LEND CLEANUP"
                );
                if (*thread).queue.get() == Queue::Faulted {
                    self.faults_outstanding -= 1;
                }
            }
            if let Some(identity) = &(*thread).identity {
                identity
                    .get()
                    .active
                    .store(ptr::null_mut(), Ordering::Release);
            }
            (*thread).art.detach_all(context);
        }
        let Thread {
            revocation,
            queue,
            futex_region,
            reply,
            objects,
            space,
            control,
            art,
            budget,
            identity,
            ..
        } = unsafe { thread.read() };
        if let Some(pending) = revocation {
            pending.work.orphan(context);
        }
        if let Some((region, lineage)) = futex_region {
            unsafe {
                let wait = ThreadStorage::futex_address(thread);
                region.get().futexes.cancel(context, wait);
                lineage.unregister_use(context, &(*wait).revocation);
            };
            region.release(context, |_, _| {});
            lineage.release(context);
        }
        if let Some(reply) = reply {
            reply.abandon(context);
        }
        budget.release(context);
        unsafe { art.release(context) };
        objects.destroy(context);
        space.close(context);
        if matches!(
            queue.get(),
            Queue::WaitingForControl | Queue::StoppedForControl
        ) {
            // Kill can retire the execution domain immediately. The reply
            // retains its control page until the peer relinquishes the link.
            unsafe { &*request }.state.with(context, |state, _| {
                state.retired = Some(control);
            });
        } else {
            unsafe { control.release(context) };
        }
        if let Some(identity) = identity {
            identity.get().close_fault(context);
            if let Some(inbox) = self.local_inbox {
                inbox.incoming.with(context, |_, held| {
                    identity.get().publish_exit(held, outcome);
                    identity.release(held, |_, _| {});
                });
            } else {
                identity.get().publish_exit(context, outcome);
                identity.release(context, |_, _| {});
            }
        }
    }
}

impl Scheduler<'static, 'static> {
    pub(super) fn on_cpu(
        cpu: LogicalCpuId,
        resources: DispatchResources<'static, 'static>,
    ) -> Self {
        Self::with_inboxes(cpu, resources, |cpu| Some(&cpu.scheduler_inbox))
    }
}

impl<'a, 'ipl> Thread<'a, 'ipl> {
    /// The scheduler owns the active port wait and its pinned storage.
    unsafe fn cancel_port_wait(
        &mut self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait<'a, 'ipl>,
        frames: &FrameAllocator<'_>,
    ) -> bool {
        let target = self.port_wait.as_ref().unwrap();
        if !unsafe { target.queue().cancel(context, wait, frames) } {
            return false;
        }
        unsafe {
            target
                .lineage()
                .unregister_use(context, &(*wait).revocation)
        };
        self.port_wait.take().unwrap().release(context);
        true
    }

    /// This storage belongs to the running Thread and is idle on entry.
    unsafe fn port(
        &mut self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait<'a, 'ipl>,
        handle: Handle,
        operation: PortOperation,
        timing: &TimingFacilities,
    ) -> Result<Option<Delivery>, StatusCode> {
        match operation {
            PortOperation::Call { deadline, .. } | PortOperation::Send { deadline, .. } => {
                let deadline = Deadline::decode(deadline)?;
                let generation = self.next_wait_generation()?;
                let objects = self.objects.access();
                let (port, badge, lineage) = objects.port_authority(handle, Rights::WRITE)?;
                let (port, lineage) = lineage.retain_with(context, || port.try_clone())?;
                drop(objects);
                let request = match operation {
                    PortOperation::Call { words, .. } => Request::Call { words, badge },
                    PortOperation::Send { words, .. } => Request::Send(Message { words, badge }),
                    _ => unreachable!(),
                };
                let target = WaitTarget::Port(port, lineage);
                let entry = unsafe { &(*wait).revocation };
                let result = unsafe {
                    target.register(context, wait).and_then(|()| {
                        target
                            .queue()
                            .submit(context, wait, request, deadline, timing)
                    })
                };
                if result == Ok(true) {
                    self.park_wait(target, generation, deadline);
                    Ok(None)
                } else {
                    unsafe { target.lineage().unregister_use(context, entry) };
                    target.release(context);
                    result.map(|_| Some(Delivery::Reply([0; 3])))
                }
            }
            PortOperation::CallRecord {
                address,
                length,
                deadline,
            } => unsafe {
                self.submit_record_call(context, wait, handle, address, length, deadline, timing)
            },
            PortOperation::Receive { deadline } => {
                if self.reply.is_some() {
                    return Err(StatusCode::BUSY);
                }
                let generation = self.next_wait_generation()?;
                let deadline = Deadline::decode(deadline)?;
                let objects = self.objects.access();
                let (port, _, lineage) = objects.port_authority(handle, Rights::READ)?;
                let (port, lineage) = lineage.retain_with(context, || port.try_clone())?;
                drop(objects);
                let target = WaitTarget::Port(port, lineage);
                let entry = unsafe { &(*wait).revocation };
                let result = unsafe {
                    target
                        .register(context, wait)
                        .and_then(|()| target.queue().receive(context, wait, deadline, timing))
                };
                self.finish_receive(context, target, entry, generation, deadline, result)
            }
            PortOperation::ReceiveRecord {
                address,
                capacity,
                slots,
                deadline,
            } => unsafe {
                self.receive_record(
                    context, wait, handle, address, capacity, slots, deadline, timing,
                )
            },
            PortOperation::ReplyReceive { words, port } => {
                self.revoke_lent_windows(context);
                let generation = self.next_wait_generation()?;
                let reply = self.regular_reply(handle)?;
                let token = reply.token;
                let port_address = reply.port.published_address();
                let objects = self.objects.access();
                let (receive_port, _, lineage) = objects.port_authority(port, Rights::READ)?;
                if receive_port.published_address() != port_address {
                    return Err(StatusCode::INVALID_ARGUMENT);
                }
                let (receive_port, lineage) =
                    lineage.retain_with(context, || receive_port.try_clone())?;
                drop(objects);
                let target = WaitTarget::Port(receive_port, lineage);
                let entry = unsafe { &(*wait).revocation };
                let result = unsafe {
                    target.register(context, wait).and_then(|()| {
                        target
                            .queue()
                            .reply_receive(context, wait, token, words, timing)
                    })
                };
                if result.is_ok() || result == Err(StatusCode::CALL_CANCELLED) {
                    self.reply.take().unwrap().release(context);
                }
                self.finish_receive(
                    context,
                    target,
                    entry,
                    generation,
                    Deadline::Infinite,
                    result,
                )
            }
            PortOperation::SignalWait { deadline } => {
                let deadline = Deadline::decode(deadline)?;
                let generation = self.next_wait_generation()?;
                let objects = self.objects.access();
                let (signal, lineage) = objects.signal_authority(handle, Rights::READ)?;
                let (signal, lineage) = lineage.retain_with(context, || signal.try_clone())?;
                drop(objects);
                let entry = unsafe { &(*wait).revocation };
                let result = unsafe {
                    lineage
                        .register_use(
                            context,
                            entry,
                            PublishedUse::SignalWait(
                                signal.published(),
                                NonNull::new_unchecked(wait.cast()),
                            ),
                        )
                        .and_then(|()| signal.wait(context, wait, deadline, timing))
                };
                match result {
                    Ok(None) => {
                        self.park_wait(WaitTarget::Signal(signal, lineage), generation, deadline);
                        Ok(None)
                    }
                    result => {
                        unsafe { lineage.unregister_use(context, entry) };
                        signal.close(context);
                        lineage.release(context);
                        result.map(|delivery| delivery.map(signal_words))
                    }
                }
            }
            PortOperation::CallInfo => {
                let reply = self.regular_reply(handle)?;
                let badge = reply.port.get().call_badge(context, reply.token, timing)?;
                Ok(Some(Delivery::Reply([badge, 0, 0])))
            }
            PortOperation::Reply(words) => {
                self.revoke_lent_windows(context);
                let reply = self.regular_reply(handle)?;
                let result = reply.send(context, words, timing);
                if !matches!(
                    result,
                    Err(StatusCode::INTERNAL_FAILURE | StatusCode::CAP_REVOKED)
                ) {
                    self.reply.take().unwrap().release(context);
                }
                result.map(|()| Some(Delivery::Reply([0; 3])))
            }
            PortOperation::DetachReply(slot) => {
                let reply = self.regular_reply(handle)?;
                if self.lent.is_some() {
                    return Err(StatusCode::BUSY);
                }
                // The resulting handle can race with cancellation just as a
                // thread-local token can. The sender validates it again.
                reply.port.get().call_badge(context, reply.token, timing)?;
                let reply = self.reply.take().unwrap();
                match self.objects.access().install_reply(slot, reply) {
                    Ok(handle) => Ok(Some(Delivery::Reply([handle.raw(), 0, 0]))),
                    Err((status, reply)) => {
                        self.reply = Some(reply);
                        Err(status)
                    }
                }
            }
            PortOperation::FaultInfo | PortOperation::FaultReply { .. } => {
                if handle.raw() & REPLY_TOKEN_BIT == 0 || handle.raw() != self.reply_generation {
                    return Err(StatusCode::FAULT_CLOSED);
                }
                let reply = self.reply.as_ref().ok_or(StatusCode::FAULT_CLOSED)?;
                let result = match operation {
                    PortOperation::FaultInfo => reply
                        .port
                        .get()
                        .inspect_fault(context, reply.token)
                        .map(Notice::details),
                    PortOperation::FaultReply { action, edits } => reply
                        .port
                        .get()
                        .resolve_fault(context, reply.token, action, edits)
                        .map(|()| [0; 3]),
                    _ => unreachable!(),
                };
                if result == Err(StatusCode::FAULT_CLOSED)
                    || (result.is_ok() && matches!(operation, PortOperation::FaultReply { .. }))
                {
                    self.reply.take().unwrap().release(context);
                }
                result.map(|words| Some(Delivery::Reply(words)))
            }
        }
    }

    fn revoke_lent_windows(&self, context: &mut KernelContext<'_>) {
        if let Some(lent) = &self.lent
            && let Some(reply) = &self.reply
            && self.art.lend_revoked(lent.slots)
        {
            reply.port.get().revoke_lend(context, lent.token);
        }
    }

    fn regular_reply(&self, handle: Handle) -> Result<&Reply<'a, 'ipl>, StatusCode> {
        if handle.raw() & REPLY_TOKEN_BIT != 0 || handle.raw() != self.reply_generation {
            return Err(StatusCode::REPLY_CLOSED);
        }
        let reply = self.reply.as_ref().ok_or(StatusCode::REPLY_CLOSED)?;
        Ok(reply)
    }

    fn finish_receive(
        &mut self,
        context: &mut KernelContext<'_>,
        target: WaitTarget<'a, 'ipl>,
        entry: &LiveUse,
        generation: u64,
        deadline: Deadline,
        result: Result<Option<Delivery>, StatusCode>,
    ) -> Result<Option<Delivery>, StatusCode> {
        match result {
            Ok(Some(delivery @ (Delivery::Call { .. } | Delivery::Fault { .. }))) => {
                unsafe { target.lineage().unregister_use(context, entry) };
                let WaitTarget::Port(port, lineage) = target else {
                    unreachable!("RECEIVE COMPLETED ON A SIGNAL");
                };
                self.wait_generation = generation;
                self.receive_call(context, port, lineage, delivery)
                    .map(Some)
            }
            Ok(Some(Delivery::CallRecord { token })) => {
                unsafe { target.lineage().unregister_use(context, entry) };
                let WaitTarget::Port(port, lineage) = target else {
                    unreachable!("RECORD CALL RECEIVED THROUGH A SIGNAL");
                };
                self.reject_record_call(context, port, lineage, token)
                    .map(Some)
            }
            Ok(None) => {
                self.park_wait(target, generation, deadline);
                Ok(None)
            }
            result => {
                unsafe { target.lineage().unregister_use(context, entry) };
                target.release(context);
                result
            }
        }
    }

    /// The running Thread's embedded wait is idle and pinned in its control page.
    unsafe fn futex_wait(
        &mut self,
        context: &mut KernelContext<'_>,
        wait: *mut futex::Wait,
        handle: Handle,
        offset: u64,
        expected: u64,
    ) -> Result<(), StatusCode> {
        let objects = self.objects.access();
        let (region, address, lineage) = objects.futex_region(handle, offset, Rights::READ)?;
        let (region, lineage) = lineage.retain_with(context, || region.try_clone())?;
        drop(objects);
        let entry = unsafe { &(*wait).revocation };
        if let Err(status) = unsafe {
            lineage
                .register_use(
                    context,
                    entry,
                    PublishedUse::FutexWait(
                        region.published_address(),
                        NonNull::new_unchecked(wait),
                    ),
                )
                .and_then(|()| {
                    region
                        .get()
                        .futexes
                        .wait(context, wait, offset, address, expected)
                })
        } {
            unsafe { lineage.unregister_use(context, entry) };
            region.release(context, |_, _| {});
            lineage.release(context);
            return Err(status);
        }
        self.futex_region = Some((region, lineage));
        Ok(())
    }

    fn next_wait_generation(&self) -> Result<u64, StatusCode> {
        self.wait_generation
            .checked_add(1)
            .filter(|&generation| generation < REPLY_TOKEN_BIT)
            .ok_or(StatusCode::LIMIT_EXCEEDED)
    }

    fn park_wait(&mut self, target: WaitTarget<'a, 'ipl>, generation: u64, deadline: Deadline) {
        self.port_wait = Some(target);
        self.wait_generation = generation;
        self.deadline = deadline;
    }

    fn receive_call(
        &mut self,
        context: &mut KernelContext<'_>,
        port: PortRef<'a, 'ipl>,
        lineage: Lineage<'a, 'ipl>,
        delivery: Delivery,
    ) -> Result<Delivery, StatusCode> {
        let (token, marker) = match delivery {
            Delivery::Call { token, .. } => (token, 0),
            Delivery::CallRecord { token } => (token, 0),
            Delivery::Fault { token, .. } => (token, REPLY_TOKEN_BIT),
            _ => unreachable!("PORT DELIVERY DOES NOT ARM A REPLY"),
        };
        if let Err(status) = Port::attach_reply_authority(&port, context, token, lineage, None) {
            port.release(context, |_, _| {});
            return Err(status);
        }
        Ok(self.arm_reply(port, token, marker, delivery))
    }

    fn arm_reply(
        &mut self,
        port: PortRef<'a, 'ipl>,
        token: u64,
        marker: u64,
        delivery: Delivery,
    ) -> Delivery {
        self.reply = Some(Reply { port, token });
        self.reply_generation = self.wait_generation | marker;
        match delivery {
            Delivery::Call { words, .. } => Delivery::Call {
                words,
                token: self.reply_generation,
            },
            Delivery::Fault { header, .. } => Delivery::Fault {
                header,
                token: self.reply_generation,
            },
            Delivery::CallRecord { .. } => Delivery::CallRecord {
                token: self.reply_generation,
            },
            _ => unreachable!("PORT DELIVERY DOES NOT ARM A REPLY"),
        }
    }

    /// The faulting Thread owns an idle wait and has returned from user mode.
    unsafe fn call_fault(
        &mut self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait<'a, 'ipl>,
        fault: ProgramFault,
        timing: &TimingFacilities,
    ) -> Result<(), StatusCode> {
        let generation = self
            .fault_generation
            .checked_add(1)
            .ok_or(StatusCode::LIMIT_EXCEEDED)?;
        self.fault_generation = generation;
        let Binding {
            port,
            actions,
            lineage,
        } = self
            .identity
            .as_ref()
            .ok_or(StatusCode::HANDLER_UNAVAILABLE)?
            .get()
            .fault_binding(context)?;
        let notice = Notice {
            fault,
            incarnation: self.incarnation,
            generation,
            actions,
        };
        // A remote receiver can act as soon as the Port publishes the fault.
        self.publish_fault(context, StatusCode::WOULD_BLOCK);
        let target = WaitTarget::Port(port, lineage);
        let entry = unsafe { &(*wait).revocation };
        let result = unsafe {
            target.register(context, wait).and_then(|()| {
                target.queue().submit(
                    context,
                    wait,
                    Request::Fault(notice),
                    Deadline::Infinite,
                    timing,
                )
            })
        };
        match result {
            Ok(parked) => {
                debug_assert!(parked);
                self.port_wait = Some(target);
                Ok(())
            }
            Err(status) => {
                unsafe { target.lineage().unregister_use(context, entry) };
                target.release(context);
                Err(status)
            }
        }
    }

    fn publish_fault(&self, context: &mut KernelContext<'_>, status: StatusCode) {
        if let Some(identity) = &self.identity {
            identity
                .get()
                .publish_fault(context, status, self.fault_generation);
        }
    }

    fn return_port(&mut self, result: ResultWords) {
        let (status, words, token) = match result {
            Ok(Delivery::Call { words, token }) => (StatusCode::OK, words, token),
            Ok(Delivery::CallRecord { token }) => (StatusCode::OK, [0; 3], token),
            Ok(Delivery::Reply(words)) => (StatusCode::OK, words, 0),
            Ok(Delivery::Fault { header, token }) => (StatusCode::OK, header, token),
            Ok(Delivery::FaultReply(_)) => unreachable!("FAULT RESULT RETURNED AS PORT WORDS"),
            Ok(Delivery::Message(Message {
                words: [a, b],
                badge,
            })) => (
                StatusCode::OK,
                [a, b, badge],
                affine_abi::syscall::PORT_MESSAGE,
            ),
            Ok(Delivery::Signal { badge, bits }) => (
                StatusCode::OK,
                [affine_abi::syscall::SIGNAL_LABEL, badge, bits],
                0,
            ),
            Err(status) => (status, [0; 3], 0),
        };
        self.registers.port_return(status, words, token);
    }
}

fn signal_words(delivery: Delivery) -> Delivery {
    match delivery {
        Delivery::Signal { bits, .. } => Delivery::Reply([bits, 0, 0]),
        _ => unreachable!("DIRECT SIGNAL WAIT RETURNED A DIFFERENT DELIVERY"),
    }
}

impl Thread<'_, '_> {
    fn publish_snapshot(&self, context: &mut KernelContext<'_>, state: ThreadState) {
        if let Some(identity) = &self.identity {
            identity.get().publish_snapshot(
                context,
                state,
                self.registers.instruction_and_stack(),
                if matches!(
                    self.queue.get(),
                    Queue::WaitingForPort | Queue::StoppedForPort
                ) {
                    self.wait_generation
                } else {
                    0
                },
            );
        }
    }
}

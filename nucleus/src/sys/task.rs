// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::objects::{ObjectRetirement, ObjectSpace, ThreadRecord, ThreadRef};
use crate::{
    libk::object_ref::ObjectRef,
    mm::{dat::SpaceRef, frames::FrameAllocator, pool::Pool},
    sync::{KernelContext, QSpinLock},
};
use affine_abi::{status::StatusCode, task::TaskState};
use core::{
    cell::UnsafeCell,
    ptr,
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
};
use intrusive_collections::{LinkedList, LinkedListAtomicLink, UnsafeRef, intrusive_adapter};

#[cfg(feature = "ipl-tests")]
#[path = "../../tests/ipl/task_fault.rs"]
pub(crate) mod ipl_tests;

/// Owns the primary Space reference and capability table of an execution
/// domain, from configuration through retirement.
#[must_use]
pub(super) struct Task<'a, 'ipl> {
    pub(super) space: SpaceRef<'a, 'ipl>,
    pub(super) objects: ObjectSpace<'a, 'ipl>,
}

impl<'a, 'ipl> Task<'a, 'ipl> {
    pub(super) fn new(space: SpaceRef<'a, 'ipl>, objects: ObjectSpace<'a, 'ipl>) -> Self {
        Self { space, objects }
    }

    pub(super) fn retire(self, pending: &mut ObjectRetirement<'a, 'ipl>) {
        pending.retire_space(self.space);
        self.objects.retire(pending);
    }

    pub(super) fn into_retirement(self) -> ObjectRetirement<'a, 'ipl> {
        let mut pending = ObjectRetirement::new();
        self.retire(&mut pending);
        pending
    }

    pub(super) fn destroy(self, context: &mut KernelContext<'_>) {
        self.into_retirement().drain(context);
    }
}

/// The original ABI transfers a private Task at configuration. The shared
/// form joins a Task whose management handle has an independent lifetime.
pub(super) enum ThreadDomain<'a, 'ipl> {
    Private(Task<'a, 'ipl>),
    Shared(TaskMember<'a, 'ipl>),
}

impl<'a, 'ipl> ThreadDomain<'a, 'ipl> {
    pub(super) fn resources(&self) -> &Task<'a, 'ipl> {
        match self {
            Self::Private(task) => task,
            Self::Shared(member) => {
                // A live membership prevents close from taking the resources.
                unsafe { member.task.get().resources() }
            }
        }
    }

    pub(super) fn is_closing(&self) -> bool {
        matches!(self, Self::Shared(member) if member.task.get().phase() != TaskState::Open)
    }

    pub(super) fn shared_phase(&self) -> Option<&AtomicU8> {
        match self {
            Self::Private(_) => None,
            Self::Shared(member) => Some(&member.task.get().phase),
        }
    }

    pub(super) fn admit_start<const RANK: u8>(
        &self,
        context: &mut KernelContext<'_, RANK>,
    ) -> Result<(), StatusCode> {
        match self {
            Self::Private(_) => Ok(()),
            Self::Shared(member) => member
                .task
                .get()
                .state
                .with(context, |_, _| member.task.get().require_open()),
        }
    }

    pub(super) fn retire(
        self,
        pending: &mut ObjectRetirement<'a, 'ipl>,
    ) -> Option<TaskMember<'a, 'ipl>> {
        match self {
            Self::Private(task) => {
                task.retire(pending);
                None
            }
            Self::Shared(member) => Some(member),
        }
    }
}

pub(super) type TaskRef<'a, 'ipl> = ObjectRef<'a, 'ipl, SharedTask<'a, 'ipl>>;

pub(super) struct SharedTask<'a, 'ipl> {
    pub(super) incarnation: u64,
    allocator: &'a FrameAllocator<'ipl>,
    state: QSpinLock<Membership<'a, 'ipl>, 3>,
    phase: AtomicU8,
    resources: UnsafeCell<Option<Task<'a, 'ipl>>>,
    close_link: LinkedListAtomicLink,
    close_work: QSpinLock<CloseWork<'a, 'ipl>, 2>,
}

struct Membership<'a, 'ipl> {
    members: LinkedList<Members<'a, 'ipl>>,
    count: u64,
}

intrusive_adapter!(Members<'a, 'ipl> =
    UnsafeRef<ThreadRecord<'a, 'ipl>>: ThreadRecord<'a, 'ipl> { task_link => LinkedListAtomicLink });

intrusive_adapter!(pub(super) CloseMembers<'a, 'ipl> =
    UnsafeRef<ThreadRecord<'a, 'ipl>>: ThreadRecord<'a, 'ipl> { task_close_link => LinkedListAtomicLink });

// Each link owns a reference transferred by ObjectRef::into_raw.
unsafe impl Send for Membership<'_, '_> {}

// The state lock protects transfer of resources. A shared borrow requires
// either that lock with the Task open, or a live membership. Close work is
// taken by one queue consumer at a time, and all owned references are Send.
unsafe impl Sync for SharedTask<'_, '_> {}

struct CloseWork<'a, 'ipl> {
    retry: LinkedList<CloseMembers<'a, 'ipl>>,
    retirement: Option<ObjectRetirement<'a, 'ipl>>,
}

// Its CSpace retirement list is exclusively owned by the close worker.
unsafe impl Send for CloseWork<'_, '_> {}

pub(super) enum CloseStep<'a, 'ipl> {
    Member(ThreadRef<'a, 'ipl>),
    Resources(Task<'a, 'ipl>),
    Waiting,
}

impl<'a, 'ipl> SharedTask<'a, 'ipl> {
    pub(super) fn allocate(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
    ) -> Result<TaskRef<'a, 'ipl>, StatusCode> {
        let incarnation = pool.new_incarnation(context)?;
        ObjectRef::new(
            context,
            pool,
            Self {
                incarnation,
                allocator: pool.allocator(),
                state: QSpinLock::new(Membership {
                    members: LinkedList::new(Members::NEW),
                    count: 0,
                }),
                phase: AtomicU8::new(TaskState::Open as u8),
                resources: UnsafeCell::new(None),
                close_link: LinkedListAtomicLink::new(),
                close_work: QSpinLock::new(CloseWork {
                    retry: LinkedList::new(CloseMembers::NEW),
                    retirement: None,
                }),
            },
        )
        .map_err(|(error, _)| error.into())
    }

    pub(super) fn install(&mut self, task: Task<'a, 'ipl>) {
        *self.resources.get_mut() = Some(task);
    }

    unsafe fn resources(&self) -> &Task<'a, 'ipl> {
        unsafe { (&*self.resources.get()).as_ref().unwrap() }
    }

    fn phase(&self) -> TaskState {
        TaskState::from_raw(self.phase.load(Ordering::Acquire)).unwrap()
    }

    fn require_open(&self) -> Result<(), StatusCode> {
        if self.phase() == TaskState::Open {
            Ok(())
        } else {
            Err(StatusCode::PEER_CLOSED)
        }
    }

    pub(super) fn info(&self, context: &mut KernelContext<'_>) -> [u64; 3] {
        self.state
            .with(context, |state, _| [self.phase() as u64, state.count, 0])
    }

    pub(super) fn retain_space(
        &self,
        context: &mut KernelContext<'_>,
    ) -> Result<SpaceRef<'a, 'ipl>, StatusCode> {
        self.state.with(context, |_, _| {
            self.require_open()?;
            Ok(unsafe { self.resources() }.space.try_clone()?)
        })
    }

    pub(super) fn admit(
        task: &TaskRef<'a, 'ipl>,
        thread: &ThreadRef<'a, 'ipl>,
        context: &mut KernelContext<'_, 2>,
    ) -> Result<TaskMember<'a, 'ipl>, StatusCode> {
        let mut retained = Some(task.try_clone()?);
        let result = task.get().state.with(context, |state, _| {
            task.get().require_open()?;
            let count = state
                .count
                .checked_add(1)
                .ok_or(StatusCode::LIMIT_EXCEEDED)?;
            let thread = thread.try_clone()?;
            let address = thread.into_raw();
            state
                .members
                .push_back(unsafe { UnsafeRef::from_raw(address) });
            state.count = count;
            Ok(TaskMember {
                task: retained.take().unwrap(),
                thread: address.addr(),
            })
        });
        if let Some(retained) = retained {
            retained.release(context, |_, _| unreachable!("ADMITTING A RELEASED TASK"));
        }
        result
    }

    /// Transfer an owning reference to close work. The sole administration
    /// capability also calls this when it is dropped during CSpace teardown.
    pub(super) fn close(task: TaskRef<'a, 'ipl>, context: &mut KernelContext<'_>) {
        let record = task.get();
        let enqueue = record.state.with(context, |_, held| {
            if record.phase() != TaskState::Open {
                return false;
            }
            record.allocator.with_publication_barrier(held, || {
                record.phase.store(TaskState::Closing as u8, Ordering::Release);
            });
            true
        });
        if enqueue {
            CloseQueue::push(context, task);
        } else {
            task.release(context, |_, _| {});
        }
    }

    pub(super) fn take_retirement(
        &self,
        context: &mut KernelContext<'_>,
    ) -> Option<ObjectRetirement<'a, 'ipl>> {
        self.close_work
            .with(context, |work, _| work.retirement.take())
    }

    pub(super) fn save_retirement(
        &self,
        context: &mut KernelContext<'_>,
        retirement: ObjectRetirement<'a, 'ipl>,
    ) {
        self.close_work
            .with(context, |work, _| work.retirement = Some(retirement));
    }

    pub(super) fn retry(&self, context: &mut KernelContext<'_>, member: ThreadRef<'a, 'ipl>) {
        self.close_work.with(context, |work, _| {
            work.retry
                .push_back(unsafe { UnsafeRef::from_raw(member.into_raw()) });
        });
    }

    pub(super) fn next(&self, context: &mut KernelContext<'_>) -> CloseStep<'a, 'ipl> {
        let next = self
            .state
            .with(context, |state, _| state.members.pop_front());
        let next = next.or_else(|| {
            self.close_work
                .with(context, |work, _| work.retry.pop_front())
        });
        if let Some(record) = next {
            return CloseStep::Member(unsafe { ThreadRef::from_raw(UnsafeRef::into_raw(record)) });
        }
        self.state.with(context, |state, _| {
            if state.count == 0 {
                // No member can borrow the resources after its retirement.
                return CloseStep::Resources(unsafe {
                    (&mut *self.resources.get()).take().unwrap()
                });
            }
            CloseStep::Waiting
        })
    }

    pub(super) fn complete(task: TaskRef<'a, 'ipl>, context: &mut KernelContext<'_>) {
        task.get()
            .phase
            .store(TaskState::Closed as u8, Ordering::Release);
        task.release(context, |_, _| {});
    }
}

#[must_use]
pub(super) struct TaskMember<'a, 'ipl> {
    task: TaskRef<'a, 'ipl>,
    thread: usize,
}

impl<'a, 'ipl> TaskMember<'a, 'ipl> {
    pub(super) fn finish<const RANK: u8>(
        self,
        context: &mut KernelContext<'_, RANK>,
        thread: &ThreadRecord<'a, 'ipl>,
    ) {
        assert_eq!(self.thread, ptr::from_ref(thread).addr());
        let retained = self.task.get().state.with(context, |state, _| {
            state.count -= 1;
            if !thread.task_link.is_linked() {
                return None;
            }
            let record = unsafe { state.members.cursor_mut_from_ptr(thread) }
                .remove()
                .unwrap();
            Some(unsafe { ThreadRef::from_raw(UnsafeRef::into_raw(record)) })
        });
        if let Some(retained) = retained {
            retained.release(context, |_, _| {
                unreachable!("MEMBER WITHOUT A RETIREMENT OWNER")
            });
        }
        self.task.release(context, |_, _| {});
    }
}

intrusive_adapter!(ClosingTasks =
UnsafeRef<SharedTask<'static, 'static>>: SharedTask<'static, 'static> {
    close_link => LinkedListAtomicLink
});

/// Queue references are erased only for storage in the funding allocator.
/// Only that allocator's schedulers can reconstruct the owning references.
pub(crate) struct CloseQueue {
    pending: AtomicBool,
    tasks: QSpinLock<LinkedList<ClosingTasks>, 1>,
}

impl CloseQueue {
    pub(crate) const fn new() -> Self {
        Self {
            pending: AtomicBool::new(false),
            tasks: QSpinLock::new(LinkedList::new(ClosingTasks::NEW)),
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    pub(super) fn push(context: &mut KernelContext<'_>, task: TaskRef<'_, '_>) {
        let queue = &task.get().allocator.task_closes;
        queue.tasks.with(context, |tasks, _| {
            tasks.push_back(unsafe { UnsafeRef::from_raw(task.into_raw().cast()) });
            queue.pending.store(true, Ordering::Release);
        });
    }

    pub(super) fn pop<'a, 'ipl>(
        allocator: &'a FrameAllocator<'ipl>,
        context: &mut KernelContext<'_>,
    ) -> Option<TaskRef<'a, 'ipl>> {
        let queue = &allocator.task_closes;
        if !queue.pending() {
            return None;
        }
        queue.tasks.with(context, |tasks, _| {
            let task = tasks.pop_front();
            queue.pending.store(!tasks.is_empty(), Ordering::Release);
            task.map(|task| unsafe { TaskRef::from_raw(UnsafeRef::into_raw(task).cast()) })
        })
    }
}

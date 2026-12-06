// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    FAULT_CLOSE_ORDERS, FaultCloseOrder, Publication, Step, TASK_CLOSE, TASK_PUBLICATION, Thread,
};
use affine_abi::{object::Handle, status::StatusCode, task::TaskState};
use std::collections::{BTreeSet, VecDeque};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Member {
    Unconfigured,
    Configured,
    StartReserved,
    Queued,
    Running,
    Retiring,
    Retired,
}

impl Member {
    fn admitted(self) -> bool {
        !matches!(self, Self::Unconfigured | Self::Retired)
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Device {
    Idle,
    InFlight,
    EngineOwned,
    Quarantined,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Phase {
    Open,
    Closing,
    Closed,
}

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd, Clone, Copy)]
struct Task<const N: usize> {
    phase: Phase,
    members: [Member; N],
    cspace_live: bool,
    reply_live: bool,
    device: Device,
}

impl<const N: usize> Task<N> {
    fn configure(&mut self, index: usize) -> StatusCode {
        match self.members[index] {
            Member::Unconfigured if self.phase == Phase::Open => {
                self.members[index] = Member::Configured;
                StatusCode::OK
            }
            Member::Configured => StatusCode::BUSY,
            _ => StatusCode::PEER_CLOSED,
        }
    }

    fn reserve_start(&mut self, index: usize) -> StatusCode {
        match self.members[index] {
            Member::Configured if self.phase == Phase::Open => {
                self.members[index] = Member::StartReserved;
                StatusCode::OK
            }
            Member::Unconfigured => StatusCode::NOT_QUIESCENT,
            _ => StatusCode::PEER_CLOSED,
        }
    }

    fn close(&mut self) {
        if self.phase == Phase::Open {
            self.phase = Phase::Closing;
        }
    }

    fn finish_close(&mut self) {
        assert_eq!(self.phase, Phase::Closing);
        assert!(self.members.iter().all(|member| !member.admitted()));
        self.cspace_live = false;
        self.reply_live = false;
        if self.device == Device::InFlight {
            self.device = Device::EngineOwned;
        }
        self.phase = Phase::Closed;
    }

    fn info(&self) -> (TaskState, u64) {
        let phase = match self.phase {
            Phase::Open => TaskState::Open,
            Phase::Closing => TaskState::Closing,
            Phase::Closed => TaskState::Closed,
        };
        let count = self
            .members
            .iter()
            .filter(|member| member.admitted())
            .count();
        (phase, count as u64)
    }

    fn check_invariants(&self) {
        if self.phase == Phase::Closed {
            assert!(self.members.iter().all(|member| !member.admitted()));
            assert!(!self.cspace_live);
            assert!(!self.reply_live);
            assert_ne!(self.device, Device::InFlight);
        } else {
            assert!(self.cspace_live);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Object {
    CSpace,
    Task,
}

struct Slots {
    slots: [(u32, Option<Object>); 2],
}

impl Slots {
    fn lookup(&self, handle: Handle) -> Result<Object, StatusCode> {
        self.slots
            .get(handle.index() as usize)
            .filter(|(generation, _)| *generation == handle.generation())
            .and_then(|(_, object)| *object)
            .ok_or(StatusCode::INVALID_HANDLE)
    }

    fn consume(&mut self, handle: Handle) {
        let (generation, object) = &mut self.slots[handle.index() as usize];
        *generation += 1;
        *object = None;
    }

    fn create(
        &mut self,
        source: Handle,
        destination: usize,
        page_available: bool,
    ) -> Result<Handle, StatusCode> {
        assert_eq!(self.lookup(source)?, Object::CSpace);
        if self.slots[destination].1.is_some() {
            return Err(StatusCode::BUSY);
        }
        if !page_available {
            return Err(StatusCode::OUT_OF_POOL);
        }
        self.consume(source);
        let (generation, object) = &mut self.slots[destination];
        *object = Some(Object::Task);
        Ok(Handle::new(destination as u32, *generation))
    }

    fn move_task(&mut self, source: Handle, destination: usize) -> Handle {
        assert_eq!(self.lookup(source), Ok(Object::Task));
        assert_eq!(self.slots[destination].1, None);
        self.consume(source);
        let (generation, object) = &mut self.slots[destination];
        *object = Some(Object::Task);
        Handle::new(destination as u32, *generation)
    }
}

#[test]
fn task_publication() {
    let mut slots = Slots {
        slots: [(1, Some(Object::CSpace)), (1, None)],
    };
    let cspace = Handle::new(0, 1);
    let mut task = None;
    for step in TASK_PUBLICATION {
        match step {
            Publication::RejectOccupiedSlot => {
                assert_eq!(slots.create(cspace, 0, true), Err(StatusCode::BUSY));
                assert_eq!(slots.lookup(cspace), Ok(Object::CSpace));
                assert_eq!(slots.slots[1], (1, None));
            }
            Publication::RejectExhaustedPool => {
                assert_eq!(slots.create(cspace, 1, false), Err(StatusCode::OUT_OF_POOL));
                assert_eq!(slots.lookup(cspace), Ok(Object::CSpace));
                assert_eq!(slots.slots[1], (1, None));
            }
            Publication::Create => task = Some(slots.create(cspace, 1, true).unwrap()),
            Publication::CheckConsumedCSpace => {
                assert_eq!(slots.lookup(cspace), Err(StatusCode::INVALID_HANDLE));
                assert_eq!(slots.lookup(task.unwrap()), Ok(Object::Task));
            }
            Publication::Move => {
                task = Some(slots.move_task(task.unwrap(), 0));
            }
            Publication::CheckMovedTask => {
                assert_eq!(
                    slots.lookup(Handle::new(1, 1)),
                    Err(StatusCode::INVALID_HANDLE)
                );
                assert_eq!(slots.lookup(cspace), Err(StatusCode::INVALID_HANDLE));
                assert_eq!(slots.lookup(task.unwrap()), Ok(Object::Task));
            }
        }
    }
}

fn index(thread: Thread) -> usize {
    match thread {
        Thread::Holder => 0,
        Thread::Starting => 1,
        Thread::Unstarted => 2,
        Thread::Late => 3,
    }
}

#[test]
fn task_close_trace() {
    let mut task = Task {
        phase: Phase::Open,
        members: [
            Member::Running,
            Member::Unconfigured,
            Member::Unconfigured,
            Member::Unconfigured,
        ],
        cspace_live: true,
        reply_live: true,
        device: Device::Idle,
    };
    for step in TASK_CLOSE {
        match *step {
            Step::Configure(thread, status) => assert_eq!(task.configure(index(thread)), status),
            Step::Start(thread, status) => {
                let index = index(thread);
                let result = task.reserve_start(index);
                if result.is_success() {
                    task = advance(task, Event::Notify, index).unwrap();
                }
                assert_eq!(result, status);
            }
            Step::Close => task.close(),
            Step::Observe(TaskState::Closed, count) => {
                for index in 0..task.members.len() {
                    for event in [Event::Accept, Event::Retire, Event::FinishRetirement] {
                        if let Some(next) = advance(task, event, index) {
                            task = next;
                            task.check_invariants();
                        }
                    }
                }
                task = advance(task, Event::ReleaseResources, 0).unwrap();
                assert_eq!(task.info(), (TaskState::Closed, count));
            }
            Step::Observe(state, count) => assert_eq!(task.info(), (state, count)),
            Step::Killed(thread) => assert_eq!(task.members[index(thread)], Member::Retired),
        }
        task.check_invariants();
    }
}

#[test]
fn fault_publication_orders_against_task_close() {
    for &order in FAULT_CLOSE_ORDERS {
        let mut task = Task {
            phase: Phase::Open,
            members: [Member::Running],
            cspace_live: true,
            reply_live: true,
            device: Device::Idle,
        };
        // The pager has inspected the delivered fault and reserved a page
        // table at this point. Neither action authorizes its publication.
        let close_first = matches!(order, FaultCloseOrder::CloseBeforeReply);
        if close_first {
            task.close();
        }
        let publish = task.phase == Phase::Open && task.reply_live;
        if publish {
            task.reply_live = false;
        }
        let charged_tables = usize::from(publish);
        assert_eq!((publish, charged_tables), (!close_first, usize::from(!close_first)));
        if !close_first {
            task.close();
        }
        for event in [Event::Retire, Event::FinishRetirement, Event::ReleaseResources] {
            task = advance(task, event, 0).unwrap();
        }
        assert_eq!(task.info(), (TaskState::Closed, 0));
        task.check_invariants();
    }
}

#[derive(Clone, Copy, Debug)]
enum Event {
    Configure,
    ReserveStart,
    Notify,
    NotifyFailed,
    Accept,
    Retire,
    FinishRetirement,
    Close,
    ReleaseResources,
    DeviceCompletion,
    Quarantine,
    Fence,
}

const MEMBER_EVENTS: [Event; 7] = [
    Event::Configure,
    Event::ReserveStart,
    Event::Notify,
    Event::NotifyFailed,
    Event::Accept,
    Event::Retire,
    Event::FinishRetirement,
];

const TASK_EVENTS: [Event; 5] = [
    Event::Close,
    Event::ReleaseResources,
    Event::DeviceCompletion,
    Event::Quarantine,
    Event::Fence,
];

fn advance<const N: usize>(mut task: Task<N>, event: Event, index: usize) -> Option<Task<N>> {
    let member = task.members[index];
    match event {
        Event::Configure if task.configure(index).is_success() => {}
        Event::ReserveStart if task.reserve_start(index).is_success() => {}
        Event::Notify if member == Member::StartReserved => task.members[index] = Member::Queued,
        Event::NotifyFailed if member == Member::StartReserved => {
            task.members[index] = Member::Configured;
        }
        Event::Accept if member == Member::Queued => task.members[index] = Member::Running,
        Event::Retire
            if member == Member::Running
                || (member == Member::Configured && task.phase == Phase::Closing) =>
        {
            task.members[index] = Member::Retiring;
        }
        Event::FinishRetirement if member == Member::Retiring => {
            task.members[index] = Member::Retired;
        }
        Event::Close if task.phase == Phase::Open => task.close(),
        Event::ReleaseResources
            if task.phase == Phase::Closing
                && task.members.iter().all(|member| !member.admitted()) =>
        {
            task.finish_close();
        }
        Event::DeviceCompletion
            if matches!(task.device, Device::InFlight | Device::EngineOwned) =>
        {
            task.device = Device::Idle;
        }
        Event::Quarantine if task.device == Device::EngineOwned => {
            task.device = Device::Quarantined
        }
        Event::Fence if task.device == Device::Quarantined => task.device = Device::Idle,
        _ => return None,
    }
    Some(task)
}

/// Explore every reachable ordering for two threads. A start reservation
/// precedes notification, and an admitted remote start stays the scheduler's
/// responsibility even if close wins before CPU acceptance.
#[test]
fn close_orders_against_starts_and_hardware_completion() {
    let initial = Task {
        phase: Phase::Open,
        members: [Member::Unconfigured, Member::Configured],
        cspace_live: true,
        reply_live: true,
        device: Device::InFlight,
    };
    let events = (0..initial.members.len())
        .flat_map(|index| MEMBER_EVENTS.into_iter().map(move |event| (event, index)))
        .chain(TASK_EVENTS.into_iter().map(|event| (event, 0)));
    let mut scheduled = VecDeque::from([initial]);
    let mut seen = BTreeSet::new();
    let mut close_before_notify = false;
    let mut close_before_accept = false;
    let mut canceled_notification = false;
    let mut quarantine = false;
    while let Some(task) = scheduled.pop_front() {
        if !seen.insert(task) {
            continue;
        }
        task.check_invariants();
        if task.phase != Phase::Open {
            for index in 0..task.members.len() {
                let mut rejected = task;
                assert!(!rejected.configure(index).is_success());
                assert!(!rejected.reserve_start(index).is_success());
                assert_eq!(rejected, task);
            }
        }
        close_before_notify |=
            task.phase == Phase::Closing && task.members.contains(&Member::StartReserved);
        close_before_accept |=
            task.phase == Phase::Closing && task.members.contains(&Member::Queued);
        quarantine |= task.phase == Phase::Closed && task.device == Device::Quarantined;
        let mut next_count = 0;
        for (event, index) in events.clone() {
            if let Some(next) = advance(task, event, index) {
                next_count += 1;
                canceled_notification |= task.phase == Phase::Closing
                    && matches!(event, Event::NotifyFailed)
                    && next.members[index] == Member::Configured;
                scheduled.push_back(next);
            }
        }
        if next_count == 0 {
            assert_eq!(task.phase, Phase::Closed);
            assert_eq!(task.device, Device::Idle);
        }
    }
    assert!(close_before_notify && close_before_accept && canceled_notification && quarantine);
}

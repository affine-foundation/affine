// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    instruction::{self, Condition, Schib, Scsw, SubchannelId, Test},
    program::{Addressing, Command, SENSE_ID_BYTES, Storage},
};
use crate::{
    hal::zarch::cpu::{
        ctlreg::Cr6,
        interrupt::{self, DispatchResult, IoInterruption, IrqContext, RegistrationError},
        inventory::CPUS,
        irq,
    },
    mm::pool::{Pool, PoolError},
    sync::KernelContext,
};
use affine_abi::device::{CONSOLE_WRITE_MAX, CssDeviceInfo};
use core::{
    cell::RefCell,
    num::NonZeroU32,
    sync::atomic::{AtomicU64, Ordering},
};

const SUBCLASS: u8 = 3;
const VECTOR: u16 = 0x80 | SUBCLASS as u16;
const ROUTE_BITS: u32 = 6;
pub(crate) const ROUTES: usize = 1 << ROUTE_BITS;
const ROUTE_MASK: u32 = ROUTES as u32 - 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Error {
    Pool(PoolError),
    Offline,
    Test(u8),
    InvalidCommand,
    Busy,
    NoPath,
    Configure(u8),
    Start(u8),
    Clear(u8),
    Cancel(u8),
    Readback,
    Rollback(u8),
    Disable(u8),
    DeviceStatus(u64),
}

impl Error {
    pub(crate) fn record(self, device: CssDeviceInfo) -> affine_messages::Record {
        use affine_messages::{Diagnostic, ids};
        let (operation, detail) = match self {
            Self::Pool(error) => return error.record(),
            Self::Offline => (1, 0),
            Self::Busy => (2, 0),
            Self::NoPath => (3, 0),
            Self::Configure(cc) => (4, u64::from(cc)),
            Self::Start(cc) => (5, u64::from(cc)),
            Self::Clear(cc) => (6, u64::from(cc)),
            Self::Disable(cc) => (7, u64::from(cc)),
            Self::InvalidCommand => (9, 0),
            Self::Cancel(cc) => (10, u64::from(cc)),
            Self::Readback => (11, 0),
            Self::Test(cc) => (12, u64::from(cc)),
            Self::Rollback(cc) => (13, u64::from(cc)),
            Self::DeviceStatus(status) => (8, status),
        };
        ids::AFNHLIO005E(u16::from(device.set), device.subchannel, operation, detail)
    }
}

#[derive(Clone, Copy)]
struct Route {
    id: SubchannelId,
    token: NonZeroU32,
    state: State,
}

#[derive(Clone, Copy)]
enum State {
    Running(Status),
    Complete(Status),
    Clearing,
    Cleared,
    Cancelled,
    Unreachable(Condition),
    Quarantined,
}

impl State {
    fn ready(self) -> bool {
        matches!(
            self,
            Self::Complete(_) | Self::Cleared | Self::Cancelled | Self::Unreachable(_)
        )
    }

    fn accept(&mut self, scsw: Scsw) {
        match self {
            Self::Running(status) if scsw.solicited_start() => {
                status.accumulate(scsw);
                if scsw.start_ended() {
                    *self = Self::Complete(*status);
                }
            }
            Self::Clearing if scsw.cleared() => *self = Self::Cleared,
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Status {
    device: u8,
    channel: u8,
    deferred: u8,
    residual: Option<u16>,
    last: u64,
}

impl Status {
    fn accumulate(&mut self, scsw: Scsw) {
        self.device |= scsw.device_status();
        self.channel |= scsw.channel_status();
        self.deferred |= scsw.deferred_condition();
        self.residual = scsw.residual().or(self.residual);
        self.last = scsw.raw();
    }

    fn byte_count(self, requested: u16) -> Result<u16, Error> {
        let valid = self.device == Scsw::CHANNEL_END | Scsw::DEVICE_END
            && self.channel == 0
            && self.deferred == 0;
        if valid && let Some(residual) = self.residual.and_then(|n| requested.checked_sub(n)) {
            return Ok(residual);
        }
        Err(Error::DeviceStatus(self.last))
    }
}

struct Slot {
    generation: u32,
    route: Option<Route>,
}

struct Table(RefCell<[Slot; ROUTES]>);

// Only the IPL CPU opens subchannels in this subclass. CR6 admits the
// subclass on that CPU alone, and all supervisor accesses mask I/O.
unsafe impl Sync for Table {}

static TABLE: Table = Table(RefCell::new(
    [const {
        Slot {
            generation: 0,
            route: None,
        }
    }; ROUTES],
));

pub(super) fn initialize(context: &mut KernelContext<'_>) -> Result<(), RegistrationError> {
    assert_eq!(context.cpu().logical_id, CPUS.bsp_id());
    irq::with_disabled(|| {
        interrupt::register(VECTOR, handle)?;
        let mut cr6 = unsafe { Cr6::read() };
        cr6.set_io_interruption_ssm(cr6.io_interruption_ssm() | (0x80 >> SUBCLASS));
        unsafe { cr6.write() };
        Ok(())
    })
}

static READY: AtomicU64 = AtomicU64::new(0);

pub(crate) fn ready_routes<const RANK: u8>(context: &KernelContext<'_, RANK>) -> u64 {
    if context.cpu().logical_id == CPUS.bsp_id() {
        READY.load(Ordering::Relaxed)
    } else {
        0
    }
}

fn handle(context: &IrqContext, interruption: IoInterruption) -> DispatchResult {
    if interruption.is_adapter()
        || context
            .cpu()
            .is_none_or(|cpu| cpu.logical_id != CPUS.bsp_id())
    {
        return DispatchResult::Unhandled;
    }

    let id = SubchannelId {
        set: interruption.subchannel_set,
        number: interruption.subchannel,
    };
    let result = instruction::test(id);
    let slot = (interruption.parameter & ROUTE_MASK) as usize;
    let mut slots = TABLE.0.borrow_mut();
    let Some(route) = &mut slots[slot].route else {
        return DispatchResult::Handled;
    };
    if route.token.get() == interruption.parameter && route.id == id {
        match result {
            Test::Pending(status) => route.state.accept(status),
            Test::Snapshot(_) => {}
            Test::Unavailable(cc) => {
                if matches!(route.state, State::Running(_) | State::Clearing) {
                    route.state = State::Unreachable(cc);
                }
            }
        }
        if route.state.ready() {
            READY.fetch_or(1 << slot, Ordering::Relaxed);
        }
    }
    DispatchResult::Handled
}

fn reserve(id: SubchannelId, slots: &mut [Slot; ROUTES]) -> Result<NonZeroU32, Error> {
    if slots
        .iter()
        .any(|slot| slot.route.is_some_and(|route| route.id == id))
    {
        return Err(Error::Busy);
    }
    let (index, slot) = slots
        .iter_mut()
        .enumerate()
        .find(|(_, slot)| slot.route.is_none() && slot.generation < u32::MAX >> ROUTE_BITS)
        .ok_or(Error::Busy)?;
    slot.generation += 1;
    let token = NonZeroU32::new((slot.generation << ROUTE_BITS) | index as u32).unwrap();
    slot.route = Some(Route {
        id,
        token,
        state: State::Running(Status::default()),
    });
    Ok(token)
}

fn checked_slot(slots: &mut [Slot; ROUTES], token: NonZeroU32) -> &mut Slot {
    let slot = &mut slots[(token.get() & ROUTE_MASK) as usize];
    assert!(
        slot.route.is_some_and(|route| route.token == token),
        "STALE CSS ROUTE"
    );
    slot
}

enum ConfigureError {
    Rejected(Condition),
    Readback,
}

fn configure(
    id: SubchannelId,
    device_number: u16,
    configuration: &Schib,
) -> Result<(), ConfigureError> {
    let mut result = instruction::modify(id, configuration);
    // An attention can become pending between the idle check and MSCH.
    // Only retry after consuming that status and confirming no activity.
    if result == Condition::StatusPending
        && let Test::Pending(_) = instruction::test(id)
        && let Test::Snapshot(status) = instruction::test(id)
        && status.idle()
    {
        result = instruction::modify(id, configuration);
    }
    if result != Condition::Accepted {
        return Err(ConfigureError::Rejected(result));
    }

    let mut readback = Schib::new();
    if instruction::store(id, &mut readback) != Condition::Accepted
        || readback
            .device(id)
            .is_none_or(|info| info.device_number != device_number)
        || !readback.routing_matches(configuration)
    {
        return Err(ConfigureError::Readback);
    }
    Ok(())
}

pub(crate) struct Transfer<'a, 'ipl> {
    id: SubchannelId,
    device_number: u16,
    token: NonZeroU32,
    paths: u8,
    storage: Storage<'a, 'ipl>,
}

impl<'a, 'ipl> Transfer<'a, 'ipl> {
    pub(crate) fn start(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        device: CssDeviceInfo,
        command: Command<'_>,
    ) -> Result<Self, Error> {
        Self::start_with_addressing(context, pool, device, command, Addressing::Direct)
    }

    fn start_with_addressing(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        device: CssDeviceInfo,
        command: Command<'_>,
        addressing: Addressing,
    ) -> Result<Self, Error> {
        if context.cpu().logical_id != CPUS.bsp_id() {
            return Err(Error::Offline);
        }
        if let Command::ConsoleWrite(bytes) = &command
            && !(1..=CONSOLE_WRITE_MAX).contains(&bytes.len())
        {
            return Err(Error::InvalidCommand);
        }
        let id = SubchannelId {
            set: device.set,
            number: device.subchannel,
        };
        let storage = Storage::allocate(context, pool, command, addressing).map_err(Error::Pool)?;
        let token = irq::with_disabled(|| {
            let mut schib = Schib::new();
            if instruction::store(id, &mut schib) != Condition::Accepted {
                return Err(Error::Offline);
            }
            let selected = schib
                .device(id)
                .filter(|info| info.device_number == device.device_number)
                .ok_or(Error::Offline)?;
            if schib.enabled() || !schib.status().idle() {
                return Err(Error::Busy);
            }
            let paths = selected.installed_paths & selected.available_paths;
            if paths == 0 {
                return Err(Error::NoPath);
            }

            let mut slots = TABLE.0.borrow_mut();
            let token = reserve(id, &mut slots)?;
            let configuration = Schib::routing(token.get(), SUBCLASS, true, paths);
            match configure(id, device.device_number, &configuration) {
                Ok(()) => {}
                Err(ConfigureError::Rejected(condition)) => {
                    checked_slot(&mut slots, token).route = None;
                    return Err(Error::Configure(condition.code()));
                }
                Err(ConfigureError::Readback) => {
                    checked_slot(&mut slots, token)
                        .route
                        .as_mut()
                        .unwrap()
                        .state = State::Quarantined;
                    return Err(Error::Readback);
                }
            }
            let result = instruction::start(id, &storage.orb(token.get(), paths));
            if result == Condition::Accepted {
                return Ok((token, paths));
            }
            // SSCH did not accept this program. Keep the subchannel reserved
            // if it cannot be disabled, but its unused storage can be returned.
            let disable = Schib::routing(0, SUBCLASS, false, paths);
            let slot = checked_slot(&mut slots, token);
            if configure(id, device.device_number, &disable).is_ok() {
                slot.route = None;
            } else {
                slot.route.as_mut().unwrap().state = State::Quarantined;
                return Err(Error::Rollback(result.code()));
            }
            Err(Error::Start(result.code()))
        });
        match token {
            Ok((token, paths)) => Ok(Self {
                id,
                device_number: device.device_number,
                token,
                paths,
                storage,
            }),
            Err(error) => {
                unsafe { storage.release(context) };
                Err(error)
            }
        }
    }

    pub(crate) fn slot(&self) -> usize {
        (self.token.get() & ROUTE_MASK) as usize
    }

    pub(crate) fn ticket(&self) -> u64 {
        u64::from(self.token.get())
    }

    pub(crate) fn ready<const RANK: u8>(&self, context: &KernelContext<'_, RANK>) -> bool {
        ready_routes(context) & (1 << self.slot()) != 0
    }

    pub(crate) fn quarantine(self, context: &KernelContext<'_>) {
        assert_eq!(context.cpu().logical_id, CPUS.bsp_id());
        irq::with_disabled(|| {
            let mut slots = TABLE.0.borrow_mut();
            let slot = checked_slot(&mut slots, self.token);
            slot.route.as_mut().unwrap().state = State::Quarantined;
            READY.fetch_and(!(1 << self.slot()), Ordering::Relaxed);
        });
        // Leaving the FrameRun charged keeps it out of the allocator until reset.
    }

    /// Try to cancel a start before issuing an asynchronous clear. Status
    /// pending leaves completion to the IRQ path, unless the deadline expires.
    pub(crate) fn cancel<const RANK: u8>(
        &self,
        context: &KernelContext<'_, RANK>,
        deadline_expired: bool,
    ) -> Result<bool, Error> {
        assert_eq!(context.cpu().logical_id, CPUS.bsp_id());
        irq::with_disabled(|| {
            if self.ready(context) {
                return Ok(false);
            }
            let condition = instruction::cancel(self.id);
            match condition {
                Condition::Accepted => {
                    let mut slots = TABLE.0.borrow_mut();
                    checked_slot(&mut slots, self.token)
                        .route
                        .as_mut()
                        .unwrap()
                        .state = State::Cancelled;
                    READY.fetch_or(1 << self.slot(), Ordering::Relaxed);
                    Ok(false)
                }
                Condition::StatusPending if !deadline_expired => Ok(false),
                Condition::StatusPending | Condition::Busy => self.clear(context).map(|()| true),
                Condition::NotOperational => Err(Error::Cancel(condition.code())),
            }
        })
    }

    pub(crate) fn clear<const RANK: u8>(
        &self,
        context: &KernelContext<'_, RANK>,
    ) -> Result<(), Error> {
        assert_eq!(context.cpu().logical_id, CPUS.bsp_id());
        irq::with_disabled(|| {
            let mut slots = TABLE.0.borrow_mut();
            let route = checked_slot(&mut slots, self.token).route.as_mut().unwrap();
            match route.state {
                State::Clearing | State::Cleared | State::Cancelled => return Ok(()),
                State::Unreachable(cc) => return Err(Error::Test(cc.code())),
                State::Quarantined => return Err(Error::Offline),
                State::Running(_) | State::Complete(_) => {}
            }
            let condition = instruction::clear(self.id);
            if condition != Condition::Accepted {
                return Err(Error::Clear(condition.code()));
            }
            route.state = State::Clearing;
            READY.fetch_and(!(1 << self.slot()), Ordering::Relaxed);
            Ok(())
        })
    }

    /// Consumes the transfer only after completed status or a clear response.
    /// If proof is missing the owner can retry or quarantine the allocation.
    pub(crate) fn finish(
        self,
        context: &mut KernelContext<'_>,
    ) -> Result<Result<Completion, Error>, (Self, Error)> {
        assert_eq!(context.cpu().logical_id, CPUS.bsp_id());
        let state = irq::with_disabled(|| {
            let mut slots = TABLE.0.borrow_mut();
            let slot = checked_slot(&mut slots, self.token);
            let state = slot.route.unwrap().state;
            match state {
                State::Running(_) | State::Clearing => return Err(Error::Busy),
                State::Unreachable(cc) => return Err(Error::Test(cc.code())),
                State::Quarantined => return Err(Error::Offline),
                State::Complete(_) | State::Cleared | State::Cancelled => {}
            }
            let configuration = Schib::routing(0, SUBCLASS, false, self.paths);
            configure(self.id, self.device_number, &configuration).map_err(
                |error| match error {
                    ConfigureError::Rejected(cc) => Error::Disable(cc.code()),
                    ConfigureError::Readback => Error::Readback,
                },
            )?;
            slot.route = None;
            READY.fetch_and(!(1 << self.slot()), Ordering::Relaxed);
            Ok(state)
        });
        let state = match state {
            Ok(state) => state,
            Err(error) => return Err((self, error)),
        };
        let result = match state {
            State::Complete(status) => status.byte_count(self.storage.count).map(|length| {
                if self.storage.sense_id {
                    let data = unsafe { self.storage.identity() };
                    Completion::SenseId { data, length }
                } else {
                    Completion::Written(length)
                }
            }),
            State::Cleared => Ok(Completion::Cleared),
            State::Cancelled => Ok(Completion::Cancelled),
            _ => unreachable!(),
        };
        unsafe { self.storage.release(context) };
        Ok(result)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Completion {
    SenseId {
        data: [u8; SENSE_ID_BYTES],
        length: u16,
    },
    Written(u16),
    Cleared,
    Cancelled,
}

#[cfg(feature = "ipl-tests")]
pub(crate) fn ipl_test(context: &mut KernelContext<'_>, pool: &Pool<'_, '_>) {
    use crate::hal::zarch::cpu::clock::{TimingFacilities, TodTicks, timer::TimerInterrupt};

    let mut console = None;
    super::discover(context, |_, device| {
        if device.device_number == 0x0009 {
            console = Some(device);
        }
        console.is_none()
    })
    .unwrap();
    let console = console.expect("MISSING CSS TEST CONSOLE");
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let await_status = |context: &mut KernelContext<'_>, transfer: &Transfer<'_, '_>| {
        const TIMEOUT: TodTicks = TodTicks::from_ns_ceil(500_000_000).unwrap();
        let start = timing.read_tod().unwrap().value.0;
        irq::with_disabled(|| {
            while !transfer.ready(context) {
                let elapsed = timing.read_tod().unwrap().value.0.wrapping_sub(start);
                let remaining = TIMEOUT.0.saturating_sub(elapsed);
                assert!(remaining != 0, "CSS COMPLETION TIMED OUT");
                TimerInterrupt::wait(context, TodTicks(remaining)).unwrap();
            }
        });
    };
    let before = pool.usage(context).unwrap();
    let run = |context: &mut KernelContext<'_>, addressing, clear, cancel| {
        let check =
            |error: Error| -> ! { crate::sys::panic::terminate(Some(error.record(console))) };
        let transfer =
            Transfer::start_with_addressing(context, pool, console, Command::SenseId, addressing)
                .unwrap_or_else(|error| check(error));
        if cancel {
            transfer
                .cancel(context, false)
                .unwrap_or_else(|error| check(error));
        }
        if clear {
            await_status(context, &transfer);
            transfer.clear(context).unwrap_or_else(|error| check(error));
        }
        await_status(context, &transfer);
        match transfer.finish(context) {
            Ok(result) => result.unwrap_or_else(|error| check(error)),
            Err((_, error)) => check(error),
        }
    };
    let id = run(context, Addressing::Direct, false, false);
    let Completion::SenseId { data, length } = id else {
        panic!("SENSE ID WAS CLEARED");
    };
    assert!(length >= 7);
    assert_eq!(&data[..3], &[0xFF, 0x32, 0x15]);
    assert_eq!(run(context, Addressing::Format2Idaw, false, false), id);
    assert_eq!(
        run(context, Addressing::Direct, true, false),
        Completion::Cleared
    );
    let cancelled = run(context, Addressing::Direct, false, true);
    assert!(
        cancelled == Completion::Cancelled || cancelled == Completion::Cleared || cancelled == id
    );
    assert_eq!(run(context, Addressing::Direct, false, false), id);
    assert_eq!(
        pool.usage(context).unwrap().charged_bytes,
        before.charged_bytes
    );
}

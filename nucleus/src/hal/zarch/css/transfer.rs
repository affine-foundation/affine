// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

mod recovery;

pub(crate) use recovery::{Quarantined, QuarantinedConfiguration, ResetError};

use super::{
    eckd::ReadKind,
    instruction::{self, Condition, Schib, Scsw, SubchannelId, Test},
    program::{Addressing, Command, Kind, SENSE_ID_BYTES, Storage},
};
use crate::{
    hal::zarch::cpu::{
        ctlreg::{Cr6, Cr14},
        interrupt::{self, DispatchResult, IoInterruption, IrqContext, RegistrationError},
        inventory::CPUS,
        irq,
    },
    mm::pool::{Pool, PoolError},
    sync::KernelContext,
};
use affine_uf::device::{CONSOLE_WRITE_MAX, CssDeviceInfo};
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
    Timeout,
    ChannelReport,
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
            Self::Timeout => (14, 0),
            Self::ChannelReport => (15, 0),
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
    attention: u8,
    listening: bool,
    sequence: u32,
}

#[derive(Clone, Copy)]
enum State {
    Idle,
    Running(Status),
    Complete(Status),
    Cancelled,
    Unreachable(Condition, Status),
    Quarantined(recovery::State),
    UnverifiedConfiguration,
}

impl State {
    fn ready(self) -> bool {
        matches!(
            self,
            Self::Complete(_) | Self::Cancelled | Self::Unreachable(..)
        )
    }

    fn accept(&mut self, scsw: Scsw) {
        match self {
            Self::Running(status) | Self::Unreachable(_, status) if scsw.solicited_start() => {
                status.accumulate(scsw);
                if scsw.start_ended() {
                    *self = Self::Complete(*status);
                }
            }
            Self::Quarantined(recovery) => recovery.accept(scsw),
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Status {
    device: u8,
    channel: u8,
    deferred: u8,
    primary: Option<(u16, u32)>,
    last: u64,
}

impl Status {
    fn accumulate(&mut self, scsw: Scsw) {
        self.device |= scsw.device_status();
        self.channel |= scsw.channel_status();
        self.deferred |= scsw.deferred_condition();
        if let Some(residual) = scsw.residual() {
            self.primary = Some((residual, scsw.command_address()));
        }
        self.last = scsw.raw();
    }

    fn byte_count(self, requested: u16, read: Option<(ReadKind, u32)>) -> Result<u16, Error> {
        let error = Error::DeviceStatus(self.last);
        let (residual, address) = self.primary.ok_or(error)?;
        if self.channel != 0 || self.deferred != 0 || residual > requested {
            return Err(error);
        }
        if let Some((kind, end)) = read {
            if address != end || (kind == ReadKind::Batch && residual != 0) {
                return Err(error);
            }
            if kind == ReadKind::Data
                && residual == requested
                && self.device == Scsw::CHANNEL_END | Scsw::DEVICE_END | Scsw::UNIT_EXCEPTION
            {
                return Ok(0);
            }
            if residual == requested {
                return Err(error);
            }
        }
        if self.device == Scsw::CHANNEL_END | Scsw::DEVICE_END {
            Ok(requested - residual)
        } else {
            Err(error)
        }
    }
}

struct Slot {
    generation: u32,
    route: Option<Route>,
}

struct Table(RefCell<[Slot; ROUTES]>);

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
        let mut cr14 = unsafe { Cr14::read() };
        cr14.set_channel_report_pending_subclass_mask(true);
        unsafe { cr14.write() };
        Ok(())
    })
}

static READY: AtomicU64 = AtomicU64::new(0);
static ATTENTION: AtomicU64 = AtomicU64::new(0);

pub(crate) fn ready_routes<const RANK: u8>(context: &KernelContext<'_, RANK>) -> u64 {
    if context.cpu().logical_id == CPUS.bsp_id() {
        READY.load(Ordering::Relaxed) | ATTENTION.load(Ordering::Relaxed)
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
    let slot = (interruption.parameter & ROUTE_MASK) as usize;
    let mut slots = TABLE.0.borrow_mut();
    let Some(route) = &mut slots[slot].route else {
        return DispatchResult::Handled;
    };
    if route.token.get() == interruption.parameter && route.id == id {
        consume_status(route, slot);
    }
    DispatchResult::Handled
}

fn consume_status(route: &mut Route, slot: usize) {
    match instruction::test(route.id) {
        Test::Pending(status) if status.unsolicited() => {
            if route.listening {
                route.attention |= status.device_status();
                if route.attention != 0 {
                    ATTENTION.fetch_or(1 << slot, Ordering::Relaxed);
                }
            }
        }
        Test::Pending(status) => route.state.accept(status),
        Test::Snapshot(_) => {}
        Test::Unavailable(cc) => {
            if let State::Running(status) = route.state {
                route.state = State::Unreachable(cc, status);
            }
        }
    }
    if route.state.ready() {
        READY.fetch_or(1 << slot, Ordering::Relaxed);
    }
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
        state: State::Idle,
        attention: 0,
        listening: false,
        sequence: 0,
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
) -> Result<Schib, ConfigureError> {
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

    let readback = read_configuration(id, device_number).ok_or(ConfigureError::Readback)?;
    if !readback.routing_matches(configuration) {
        return Err(ConfigureError::Readback);
    }
    Ok(readback)
}

/// Retire the loader's routing before the nucleus publishes the IPL endpoint.
pub(super) fn retire_ipl_route(id: SubchannelId, device: CssDeviceInfo) -> Result<(), Error> {
    let current = read_configuration(id, device.device_number).ok_or(Error::Offline)?;
    if !current.status().idle() {
        return Err(Error::Busy);
    }
    if current.enabled() {
        disable_route(id, device.device_number, 0)?;
    }
    Ok(())
}

fn disable_route(id: SubchannelId, device_number: u16, paths: u8) -> Result<(), Error> {
    let disabled = Schib::routing(0, SUBCLASS, false, paths);
    let current = configure(id, device_number, &disabled).map_err(|error| match error {
        ConfigureError::Rejected(cc) => Error::Disable(cc.code()),
        ConfigureError::Readback => Error::Readback,
    })?;
    if !current.status().idle() {
        return Err(Error::Readback);
    }
    Ok(())
}

fn read_configuration(id: SubchannelId, device_number: u16) -> Option<Schib> {
    let mut schib = Schib::new();
    if instruction::store(id, &mut schib) != Condition::Accepted {
        return None;
    }
    schib
        .device(id)
        .filter(|info| info.device_number == device_number)?;
    Some(schib)
}

#[derive(Clone, Copy)]
struct Configuration {
    id: SubchannelId,
    device_number: u16,
    token: NonZeroU32,
    paths: u8,
}

impl Configuration {
    fn open(device: CssDeviceInfo, slots: &mut [Slot; ROUTES]) -> Result<Self, StartError> {
        let id = SubchannelId {
            set: device.set,
            number: device.subchannel,
        };
        let current = read_configuration(id, device.device_number).ok_or(Error::Offline)?;
        if current.enabled() || !current.status().idle() {
            return Err(Error::Busy.into());
        }
        let selected = current.device(id).ok_or(Error::Offline)?;
        let paths = selected.installed_paths & selected.available_paths;
        if paths == 0 {
            return Err(Error::NoPath.into());
        }
        let token = reserve(id, slots)?;
        let configuration = Self {
            id,
            token,
            paths,
            device_number: device.device_number,
        };
        let slot = checked_slot(slots, token);
        match configure(id, device.device_number, &configuration.enabled()) {
            Ok(_) => Ok(configuration),
            Err(ConfigureError::Rejected(cc)) => {
                slot.route = None;
                Err(Error::Configure(cc.code()).into())
            }
            Err(ConfigureError::Readback) => Err(configuration.quarantine(slot, Error::Readback)),
        }
    }

    fn quarantine(self, slot: &mut Slot, error: Error) -> StartError {
        slot.route.as_mut().unwrap().state = State::UnverifiedConfiguration;
        StartError::UnverifiedConfiguration(error, QuarantinedConfiguration(self))
    }

    fn slot(&self) -> usize {
        (self.token.get() & ROUTE_MASK) as usize
    }

    fn enabled(&self) -> Schib {
        Schib::routing(self.token.get(), SUBCLASS, true, self.paths)
    }

    fn disable(&self) -> Result<(), Error> {
        disable_route(self.id, self.device_number, self.paths)
    }
}

pub(crate) enum StartError {
    Failed(Error),
    UnverifiedConfiguration(Error, QuarantinedConfiguration),
}

impl From<Error> for StartError {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

pub(crate) struct Transfer<'a, 'ipl> {
    configuration: Configuration,
    storage: Storage<'a, 'ipl>,
    ticket: u64,
    listening: bool,
}

impl<'a, 'ipl> Transfer<'a, 'ipl> {
    /// For an ECKD read the caller holds the destination binding until
    /// finish verifies quiescence or quarantine retains the DMA pin.
    pub(crate) unsafe fn start(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        device: CssDeviceInfo,
        command: Command<'_>,
    ) -> Result<Self, StartError> {
        Self::start_with_addressing(context, pool, device, command, Addressing::Direct)
    }

    fn start_with_addressing(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        device: CssDeviceInfo,
        command: Command<'_>,
        addressing: Addressing,
    ) -> Result<Self, StartError> {
        if context.cpu().logical_id != CPUS.bsp_id() {
            return Err(Error::Offline.into());
        }
        if let Command::ConsoleWrite(bytes) = &command
            && !(1..=CONSOLE_WRITE_MAX).contains(&bytes.len())
        {
            return Err(Error::InvalidCommand.into());
        }
        let storage = Storage::allocate(context, pool, command, addressing).map_err(Error::Pool)?;
        let configuration = irq::with_disabled(|| {
            let mut slots = TABLE.0.borrow_mut();
            let configuration = Configuration::open(device, &mut slots)?;
            let result = instruction::start(
                configuration.id,
                &storage.orb(configuration.token.get(), configuration.paths),
            );
            let slot = checked_slot(&mut slots, configuration.token);
            if result == Condition::Accepted {
                slot.route.as_mut().unwrap().state = State::Running(Status::default());
                return Ok(configuration);
            }
            // No command storage was published. Keep only an uncertain route.
            if configuration.disable().is_err() {
                return Err(configuration.quarantine(slot, Error::Rollback(result.code())));
            }
            slot.route = None;
            Err(Error::Start(result.code()).into())
        });
        match configuration {
            Ok(configuration) => Ok(Self {
                configuration,
                storage,
                ticket: u64::from(configuration.token.get()),
                listening: false,
            }),
            Err(error) => {
                unsafe { storage.release(context) };
                Err(error)
            }
        }
    }

    pub(crate) fn slot(&self) -> usize {
        self.configuration.slot()
    }

    pub(crate) fn ticket(&self) -> u64 {
        self.ticket
    }

    pub(crate) fn ready<const RANK: u8>(&self, context: &KernelContext<'_, RANK>) -> bool {
        context.cpu().logical_id == CPUS.bsp_id()
            && READY.load(Ordering::Relaxed) & (1 << self.slot()) != 0
    }

    /// Cancel a queued request. If CSS has begun execution, the engine
    /// waits for ending status or quarantines on timeout.
    pub(crate) fn cancel<const RANK: u8>(
        &self,
        context: &KernelContext<'_, RANK>,
    ) -> Result<(), Error> {
        assert_eq!(context.cpu().logical_id, CPUS.bsp_id());
        if matches!(self.storage.kind, Kind::TerminalRead) {
            return Ok(());
        }
        irq::with_disabled(|| {
            if self.ready(context) {
                return Ok(());
            }
            let condition = instruction::cancel(self.configuration.id);
            match condition {
                Condition::Accepted => {
                    let mut slots = TABLE.0.borrow_mut();
                    checked_slot(&mut slots, self.configuration.token)
                        .route
                        .as_mut()
                        .unwrap()
                        .state = State::Cancelled;
                    READY.fetch_or(1 << self.slot(), Ordering::Relaxed);
                    Ok(())
                }
                Condition::StatusPending | Condition::Busy => Ok(()),
                Condition::NotOperational => Err(Error::Cancel(condition.code())),
            }
        })
    }

    /// Consumes the transfer after ending status or cancellation of a queued start.
    /// If proof is missing the owner can retry or quarantine the allocation.
    pub(crate) fn finish(
        self,
        context: &mut KernelContext<'_>,
    ) -> Result<Result<Completion<'a, 'ipl>, Error>, (Self, Error)> {
        assert_eq!(context.cpu().logical_id, CPUS.bsp_id());
        let state = irq::with_disabled(|| {
            let mut slots = TABLE.0.borrow_mut();
            let slot = checked_slot(&mut slots, self.configuration.token);
            let state = slot.route.unwrap().state;
            match state {
                State::Running(_) => return Err(Error::Timeout),
                State::Unreachable(cc, _) => return Err(Error::Test(cc.code())),
                State::Idle | State::Quarantined(_) | State::UnverifiedConfiguration => {
                    return Err(Error::Offline);
                }
                State::Complete(_) | State::Cancelled => {}
            }
            if self.listening {
                slot.route.as_mut().unwrap().state = State::Idle;
            } else {
                self.configuration.disable()?;
                slot.route = None;
            }
            READY.fetch_and(!(1 << self.slot()), Ordering::Relaxed);
            Ok(state)
        });
        let state = match state {
            Ok(state) => state,
            Err(error) => return Err((self, error)),
        };
        let result = match state {
            State::Complete(status)
                if matches!(self.storage.kind, Kind::TerminalRead | Kind::CtcRead) =>
            {
                match status.byte_count(self.storage.count, None) {
                    Ok(length) => {
                        return Ok(Ok(Completion::Input(Input {
                            storage: self.storage,
                            length,
                        })));
                    }
                    Err(error) => Err(error),
                }
            }
            State::Complete(status) => {
                let read = match self.storage.kind {
                    Kind::Read(kind) => Some((kind, self.storage.eckd_end.unwrap())),
                    _ => None,
                };
                status
                    .byte_count(self.storage.count, read)
                    .map(|length| match self.storage.kind {
                        Kind::SenseId => {
                            let data = unsafe { self.storage.identity() };
                            Completion::SenseId { data, length }
                        }
                        Kind::Write => Completion::Written(length),
                        Kind::Read(_) => Completion::Read(length),
                        Kind::TerminalRead | Kind::CtcRead => unreachable!(),
                    })
            }
            State::Cancelled => Ok(Completion::Cancelled),
            _ => unreachable!(),
        };
        unsafe { self.storage.release(context) };
        Ok(result)
    }
}

pub(crate) enum Completion<'a, 'ipl> {
    SenseId {
        data: [u8; SENSE_ID_BYTES],
        length: u16,
    },
    Written(u16),
    Read(u16),
    Input(Input<'a, 'ipl>),
    Cancelled,
}

pub(crate) struct Input<'a, 'ipl> {
    storage: Storage<'a, 'ipl>,
    length: u16,
}

impl Input<'_, '_> {
    pub(crate) fn bytes(&self) -> &[u8] {
        unsafe { self.storage.input(self.length) }
    }

    pub(crate) fn release(self, context: &mut KernelContext<'_>) {
        unsafe { self.storage.release(context) };
    }
}

mod listener;
pub(crate) use listener::Listener;

#[cfg(feature = "ipl-tests")]
#[path = "../../../../tests/ipl/css.rs"]
pub(crate) mod ipl;

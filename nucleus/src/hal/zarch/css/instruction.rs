// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use core::arch::asm;

const SID_ONE: u32 = 1 << 16;
const SID_SET_SHIFT: u32 = 17;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SubchannelId {
    pub(super) set: u8,
    pub(super) number: u16,
}

impl SubchannelId {
    pub(super) const fn from_operand(operand: u32) -> Option<Self> {
        let id = Self {
            set: ((operand >> SID_SET_SHIFT) & 3) as u8,
            number: operand as u16,
        };
        if id.operand() == operand {
            Some(id)
        } else {
            None
        }
    }

    pub(super) const fn operand(self) -> u32 {
        (self.set as u32) << SID_SET_SHIFT | SID_ONE | self.number as u32
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Condition {
    Accepted,
    StatusPending,
    Busy,
    NotOperational,
}

impl Condition {
    pub(super) const fn code(self) -> u8 {
        self as u8
    }
}

// All these S-format instructions name a subchannel in GPR 1.
macro_rules! subchannel {
    ($instruction:literal, $id:expr $(, $operand:expr, $class:ident)?) => {{
        let cc: u32;
        unsafe {
            asm!(
                $instruction,
                "ipm {cc}",
                "srl {cc},28",
                in("r1") u64::from($id.operand()),
                $(operand = in($class) $operand,)?
                cc = lateout(reg) cc,
                options(nostack),
            );
        }
        match cc & 3 {
            0 => Condition::Accepted,
            1 => Condition::StatusPending,
            2 => Condition::Busy,
            _ => Condition::NotOperational,
        }
    }};
}

const PMCW_ISC: u32 = 7 << 27;
const PMCW_ENABLED: u32 = 1 << 23;
pub(super) const PMCW_DEVICE_NUMBER_VALID: u32 = 1 << 16;
pub(super) const PMCW_SUBCHANNEL_TYPE: u32 = 7 << 21;

/// A word-aligned Subchannel-Information Block (PoP 15-3).
#[repr(C)]
pub(super) struct Schib(pub(super) [u32; 13]);

impl Schib {
    pub(super) const fn new() -> Self {
        Self([0; 13])
    }

    pub(super) fn routing(parameter: u32, subclass: u8, enabled: bool, paths: u8) -> Self {
        let mut schib = Self::new();
        schib.0[0] = parameter;
        schib.0[1] = u32::from(subclass) << 27;
        schib.0[2] = u32::from(paths) << 24;
        schib.0[3] = u32::from(paths) << 8;
        if enabled {
            schib.0[1] |= PMCW_ENABLED;
        }
        schib
    }

    pub(super) fn routing_matches(&self, configuration: &Self) -> bool {
        self.0[0] == configuration.0[0]
            && self.0[1] & (PMCW_ISC | PMCW_ENABLED) == configuration.0[1]
    }

    pub(super) fn enabled(&self) -> bool {
        self.0[1] & PMCW_ENABLED != 0
    }

    pub(super) fn status(&self) -> Scsw {
        Scsw {
            control: self.0[7],
            command_address: self.0[8],
            status: self.0[9],
        }
    }
}

/// A command-mode Operation-Request Block without its optional extension.
#[repr(C)]
pub(super) struct CommandOrb {
    pub(super) parameter: u32,
    pub(super) control: u32,
    pub(super) program: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Scsw {
    control: u32,
    command_address: u32,
    status: u32,
}

impl Scsw {
    const STATUS: u32 = 0x1F;
    const ALERT: u32 = 1 << 4;
    const SECONDARY: u32 = 1 << 1;
    const START: u32 = 1 << 14;
    const CLEAR: u32 = 1 << 12;
    const FUNCTION: u32 = 0x7000;
    const ACTIVITY: u32 = 0x0000_0FE0;
    const CLEAR_PENDING: u32 = 1 << 8;
    const INTERMEDIATE: u32 = 1 << 3;
    const PRIMARY: u32 = 1 << 2;
    const PENDING: u32 = 1;
    const DEFERRED_CC: u32 = 3 << 24;

    pub(super) const CHANNEL_END: u8 = 0x08;
    pub(super) const DEVICE_END: u8 = 0x04;
    pub(super) const UNIT_EXCEPTION: u8 = 0x01;

    pub(super) fn idle(self) -> bool {
        self.control & (Self::ACTIVITY | Self::PENDING) == 0
    }

    pub(super) fn unsolicited(self) -> bool {
        self.control & (Self::FUNCTION | Self::STATUS) == Self::ALERT | Self::PENDING
    }

    /// Clear-function ending status. The clear-pending bit in the IRB
    /// reports that the channel could not confirm issuing a clear signal.
    pub(super) fn clear_result(self) -> Option<bool> {
        let fields = Self::FUNCTION | Self::ACTIVITY | Self::STATUS;
        (self.control & (fields & !Self::CLEAR_PENDING) == Self::CLEAR | Self::PENDING)
            .then_some(self.control & Self::CLEAR_PENDING == 0)
    }

    pub(super) fn solicited_start(self) -> bool {
        self.control & Self::START != 0
            && (self.deferred_condition() != 0
                || self.control & Self::STATUS != Self::PENDING | Self::ALERT)
    }

    pub(super) fn start_ended(self) -> bool {
        let status = self.control & Self::STATUS;
        self.control & Self::FUNCTION == Self::START
            && self.solicited_start()
            && self.control & (Self::ACTIVITY | Self::INTERMEDIATE) == 0
            && (status & Self::SECONDARY != 0
                || status == Self::PENDING
                || status == Self::ALERT | Self::PENDING)
    }

    pub(super) fn deferred_condition(self) -> u8 {
        ((self.control & Self::DEFERRED_CC) >> 24) as u8
    }

    pub(super) fn device_status(self) -> u8 {
        (self.status >> 24) as u8
    }

    pub(super) fn channel_status(self) -> u8 {
        (self.status >> 16) as u8
    }

    pub(super) fn residual(self) -> Option<u16> {
        (self.control & Self::PRIMARY != 0).then_some(self.status as u16)
    }

    pub(super) fn command_address(self) -> u32 {
        self.command_address & 0x7FFF_FFFF
    }

    pub(super) fn raw(self) -> u64 {
        (u64::from(self.control) << 32) | u64::from(self.status)
    }
}

/// Full IRB storage including the optional extended measurement words (PoP 16-7).
#[repr(C)]
struct Irb([u32; 24]);

const _: () = {
    assert!(size_of::<Schib>() == 52);
    assert!(size_of::<CommandOrb>() == 12);
    assert!(size_of::<Irb>() == 96);
};

pub(super) enum Test {
    Pending(Scsw),
    Snapshot(Scsw),
    Unavailable(Condition),
}

pub(super) fn store(id: SubchannelId, schib: &mut Schib) -> Condition {
    subchannel!(
        "stsch 0({operand})",
        id,
        core::ptr::from_mut(schib),
        reg_addr
    )
}

pub(super) fn modify(id: SubchannelId, schib: &Schib) -> Condition {
    subchannel!(
        "msch 0({operand})",
        id,
        core::ptr::from_ref(schib),
        reg_addr
    )
}

pub(super) fn start(id: SubchannelId, orb: &CommandOrb) -> Condition {
    subchannel!("ssch 0({operand})", id, core::ptr::from_ref(orb), reg_addr)
}

pub(super) fn cancel(id: SubchannelId) -> Condition {
    subchannel!("xsch", id)
}

pub(super) fn clear(id: SubchannelId) -> Condition {
    subchannel!("csch", id)
}

pub(super) fn test(id: SubchannelId) -> Test {
    let mut irb = Irb([0; 24]);
    let cc = subchannel!(
        "tsch 0({operand})",
        id,
        core::ptr::from_mut(&mut irb),
        reg_addr
    );
    let status = Scsw {
        control: irb.0[0],
        command_address: irb.0[1],
        status: irb.0[2],
    };
    match cc {
        Condition::Accepted => Test::Pending(status),
        Condition::StatusPending => Test::Snapshot(status),
        other => Test::Unavailable(other),
    }
}

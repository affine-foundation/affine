// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{hal::zarch::cpu::interrupt, sys::panic::terminate};
use affine_messages::ids;
use core::{
    arch::asm,
    sync::atomic::{AtomicBool, Ordering},
};

const BATCH: u8 = 16;
const OVERFLOW: u32 = 1 << 29;
const CHAINED: u32 = 1 << 28;
const RESERVED: u32 = (1 << 31) | (1 << 22);
const SUBCHANNEL: u32 = 3 << 24;
const SOURCE: u32 = 0xF << 24;
const RESOURCE: u32 = 0xFFFF;
// PoP chapter 17, RSID bits 10 and 11 in the MSS extension word.
const SET_SHIFT: u32 = 4;
const SET: u32 = 3 << SET_SHIFT;

static MULTIPLE_SETS: AtomicBool = AtomicBool::new(false);

pub(super) fn enable_multiple_sets() {
    MULTIPLE_SETS.store(true, Ordering::Relaxed);
}

pub(crate) enum ReportScope {
    Subchannel { set: u8, number: u16 },
    AllRoutes,
}

#[derive(Default)]
enum Chain {
    #[default]
    None,
    Subchannel(u32),
    Other,
}

#[derive(Default)]
pub(crate) struct ChannelReports {
    chain: Chain,
}

impl ChannelReports {
    /// The BSP scheduler is the sole consumer. Keep unfinished chains across batches.
    pub(crate) fn drain(&mut self, mut report: impl FnMut(ReportScope)) -> u8 {
        for count in 0..BATCH {
            let Some(word) = store_word() else {
                if !matches!(core::mem::take(&mut self.chain), Chain::None) {
                    report(ReportScope::AllRoutes);
                }
                interrupt::channel_reports_drained();
                return count;
            };
            if let Some(scope) = self.decode(word) {
                report(scope);
            }
        }
        BATCH
    }

    fn decode(&mut self, word: u32) -> Option<ReportScope> {
        use ReportScope::{AllRoutes, Subchannel};

        if word & OVERFLOW != 0 {
            self.chain = Chain::None;
            return Some(AllRoutes);
        }
        let chained = word & CHAINED != 0;
        if word & RESERVED != 0 {
            self.chain = if chained { Chain::Other } else { Chain::None };
            return Some(AllRoutes);
        }
        match core::mem::take(&mut self.chain) {
            Chain::None if word & SOURCE == SUBCHANNEL => {
                if chained {
                    self.chain = Chain::Subchannel(word);
                    None
                } else if MULTIPLE_SETS.load(Ordering::Relaxed) {
                    Some(AllRoutes)
                } else {
                    Some(Subchannel {
                        set: 0,
                        number: word as u16,
                    })
                }
            }
            Chain::Subchannel(head)
                if !chained
                    && (head ^ word) & !(CHAINED | RESOURCE) == 0
                    && word & RESOURCE & !SET == 0 =>
            {
                Some(Subchannel {
                    set: ((word & SET) >> SET_SHIFT) as u8,
                    number: head as u16,
                })
            }
            _ => {
                if chained {
                    self.chain = Chain::Other;
                }
                Some(AllRoutes)
            }
        }
    }
}

fn store_word() -> Option<u32> {
    let mut word = 0u32;
    let condition: u32;
    // STCRW stores into an aligned fullword and consumes one report on CC 0.
    unsafe {
        asm!(
            "stcrw 0({word})",
            "ipm {condition}",
            "srl {condition},28",
            word = in(reg_addr) &mut word,
            condition = lateout(reg) condition,
            options(nostack),
        );
    }
    match condition & 3 {
        0 => Some(word),
        1 => None,
        condition => terminate(Some(ids::AFNHLIO007C(condition as u8))),
    }
}

// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    hal::zarch::cpu::{facility::Facility, storage_key},
    mm::{
        boot::PAGE_SIZE,
        region::{DmaWritePin, RegionRef},
    },
    sync::KernelContext,
};
use affine_abi::{
    address::{PhysAddr, PhysRange},
    device::CSS_DMA_MAX,
    status::StatusCode,
};

// The first IDAW may start in the last byte of its page. Subsequent
// format-2 entries start at 4 KiB boundaries.
pub(super) const MAX_IDAWS: usize = (CSS_DMA_MAX + PAGE_SIZE - 1).div_ceil(PAGE_SIZE) as usize;
pub(super) const CSS_KEY: u8 = 7;
pub(super) const STAGING_KEY: u8 = (CSS_KEY << 4) | 0x08;

#[must_use]
pub(crate) struct DmaBuffer<'a, 'ipl> {
    pin: DmaWritePin<'a, 'ipl>,
    saved_keys: Option<[u8; MAX_IDAWS]>,
}

impl<'a, 'ipl> DmaBuffer<'a, 'ipl> {
    pub(crate) fn acquire(
        context: &mut KernelContext<'_>,
        region: &RegionRef<'a, 'ipl>,
        offset: u64,
        length: u64,
    ) -> Result<Self, StatusCode> {
        if !(1..=CSS_DMA_MAX).contains(&length) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        let pin = DmaWritePin::acquire(context, region, offset, length)?;
        let mut buffer = Self {
            pin,
            saved_keys: None,
        };
        if !context.cpu().facilities.has(Facility::SkeyRemoval) {
            let mut saved = [0; MAX_IDAWS];
            for (key, page) in saved.iter_mut().zip(page_starts(buffer.pin.range())) {
                // Pinning excludes other CSS bindings for this Region. Use a
                // quiescing key update because CPU mappings can stay active.
                unsafe {
                    *key = storage_key::read(page);
                    storage_key::write::<{ storage_key::QUIESCING }>(
                        page,
                        (CSS_KEY << 4) | (*key & 0x0E),
                    );
                }
            }
            buffer.saved_keys = Some(saved);
        }
        Ok(buffer)
    }

    pub(crate) fn target(&self, offset: u64, count: u16) -> Result<DmaDestination, StatusCode> {
        let binding = self.pin.range();
        let start = binding
            .start()
            .get()
            .checked_add(offset)
            .ok_or(StatusCode::INVALID_ADDRESS)?;
        let range = PhysRange::from_start_len(PhysAddr::new(start), u64::from(count))
            .map_err(|_| StatusCode::INVALID_ARGUMENT)?;
        if !binding.contains(range) {
            return Err(StatusCode::INVALID_ADDRESS);
        }
        Ok(DmaDestination(range))
    }

    /// Only call after the binding can no longer be used by CSS.
    pub(crate) unsafe fn release(self, context: &mut KernelContext<'_>) {
        if let Some(saved) = self.saved_keys {
            for (key, page) in saved.into_iter().zip(page_starts(self.pin.range())) {
                unsafe {
                    let rc = storage_key::read(page) & 0x06;
                    storage_key::write::<{ storage_key::QUIESCING }>(page, key | rc);
                }
            }
        }
        unsafe { self.pin.release(context) };
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DmaDestination(PhysRange);

impl DmaDestination {
    pub(super) fn count(self) -> u16 {
        self.0.byte_len() as u16
    }

    pub(super) fn addresses(self) -> impl Iterator<Item = u64> {
        core::iter::once(self.0.start().get()).chain(page_starts(self.0).skip(1).map(PhysAddr::get))
    }

    pub(super) fn records(self, count: u16) -> impl ExactSizeIterator<Item = Self> {
        let bytes = u64::from(count);
        assert!(
            self.0.byte_len().is_multiple_of(bytes),
            "INVALID CSS RECORD SIZE"
        );
        (0..usize::from(self.count() / count)).map(move |index| {
            let address = PhysAddr::new(self.0.start().get() + index as u64 * bytes);
            Self(PhysRange::from_start_len(address, bytes).unwrap())
        })
    }
}

fn page_starts(range: PhysRange) -> impl Iterator<Item = PhysAddr> {
    let base = range.start().get() & !(PAGE_SIZE - 1);
    (base..range.end().get())
        .step_by(PAGE_SIZE as usize)
        .map(PhysAddr::new)
}

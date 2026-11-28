// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use bitvec::{order::Lsb0, slice::BitSlice, view::BitView};
use core::{mem::MaybeUninit, ops::Range, slice};

pub struct Bitmap<'a> {
    bits: &'a mut BitSlice<u64, Lsb0>,
}

impl<'a> Bitmap<'a> {
    pub const fn words(len: usize) -> usize {
        len.div_ceil(u64::BITS as usize)
    }

    /// Initialize a bitmap in caller-owned storage. A short buffer is rejected.
    pub fn new(storage: &'a mut [MaybeUninit<u64>], len: usize) -> Option<Self> {
        let words = storage.get_mut(..Self::words(len))?;
        // BitVec encodes the bit length in slice metadata. Check the
        // rounded storage length before creating its full-width view.
        if words.len() > BitSlice::<u64, Lsb0>::MAX_BITS / u64::BITS as usize {
            return None;
        }
        words.fill(MaybeUninit::new(0));
        // The initialized words stay exclusively borrowed by the bitmap.
        let words =
            unsafe { slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u64>(), words.len()) };
        Some(Self {
            bits: words.view_bits_mut::<Lsb0>().get_mut(..len)?,
        })
    }

    /// Return the absolute index of the last set bit in the requested range.
    pub fn last_set(&self, range: Range<usize>) -> Option<usize> {
        let start = range.start;
        self.bits[range].last_one().map(|offset| start + offset)
    }

    pub fn fill(&mut self, range: Range<usize>, value: bool) {
        self.bits[range].fill(value);
    }
}

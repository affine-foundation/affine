// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use bitvec::{order::Lsb0, slice::BitSlice, view::BitView};
use core::{mem::MaybeUninit, ops::Range, slice};

const WORD_BITS: usize = u64::BITS as usize;
const MAX_LEVELS: usize = usize::BITS.div_ceil(u64::BITS.trailing_zeros()) as usize;

pub struct Bitmap<'a> {
    levels: heapless::Vec<&'a mut BitSlice<u64, Lsb0>, MAX_LEVELS>,
}

impl<'a> Bitmap<'a> {
    pub const fn words(mut len: usize) -> usize {
        let mut total = 0;
        loop {
            len = len.div_ceil(WORD_BITS);
            total += len;
            if len <= 1 {
                return total;
            }
        }
    }

    /// Initialize a bitmap in caller-owned storage. A short buffer is rejected.
    pub fn new(storage: &'a mut [MaybeUninit<u64>], mut len: usize) -> Option<Self> {
        let mut storage = storage.get_mut(..Self::words(len))?;
        // BitVec encodes the bit length in slice metadata. Check the
        // rounded storage length before creating its full-width view.
        if len.div_ceil(WORD_BITS) > BitSlice::<u64, Lsb0>::MAX_BITS / WORD_BITS {
            return None;
        }
        let mut levels = heapless::Vec::new();
        loop {
            let count = len.div_ceil(WORD_BITS);
            let (words, remaining) = storage.split_at_mut(count);
            words.fill(MaybeUninit::new(0));
            // The initialized words stay exclusively borrowed by the bitmap.
            let words = unsafe {
                slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u64>(), count)
            };
            levels.push(words.view_bits_mut::<Lsb0>().get_mut(..len)?).ok()?;
            if count <= 1 {
                return Some(Self { levels });
            }
            storage = remaining;
            len = count;
        }
    }

    /// Return the absolute index of the last set bit in the requested range.
    pub fn last_set(&self, range: Range<usize>) -> Option<usize> {
        let start = range.start;
        self.levels[0][range].last_one().map(|offset| start + offset)
    }

    /// Search for a free bit, skipping words marked full in the summary.
    pub fn last_clear(&self, range: Range<usize>) -> Option<usize> {
        assert!(range.start <= range.end && range.end <= self.levels[0].len());
        self.last_clear_at(0, range)
    }

    fn last_clear_at(&self, level: usize, range: Range<usize>) -> Option<usize> {
        if range.is_empty() {
            return None;
        }
        let bits = &self.levels[level];
        let last_word = (range.end - 1) / WORD_BITS;
        let suffix = range.start.max(last_word * WORD_BITS);
        if let Some(offset) = bits[suffix..range.end].last_zero() {
            return Some(suffix + offset);
        }
        if suffix == range.start {
            return None;
        }
        let first_full = range.start.div_ceil(WORD_BITS);
        if let Some(word) = self.last_clear_at(level + 1, first_full..last_word) {
            let word = word * WORD_BITS;
            return Some(word + bits[word..word + WORD_BITS].last_zero().unwrap());
        }
        bits[range.start..first_full * WORD_BITS]
            .last_zero()
            .map(|offset| range.start + offset)
    }

    pub fn fill(&mut self, range: Range<usize>, value: bool) {
        self.levels[0][range.clone()].fill(value);
        if range.is_empty() {
            return;
        }
        let mut changed = range;
        for level in 1..self.levels.len() {
            let (lower, higher) = self.levels.split_at_mut(level);
            let bits = &*lower[level - 1];
            let summary = &mut higher[0];
            changed = changed.start / WORD_BITS..changed.end.div_ceil(WORD_BITS);
            for word in changed.clone() {
                let start = word * WORD_BITS;
                summary.set(word, bits[start..(start + WORD_BITS).min(bits.len())].all());
            }
        }
    }
}

// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use core::sync::atomic::{AtomicU8, Ordering};

#[repr(u8)]
#[derive(Clone, Copy)]
pub enum State {
    Initializing = b'I',
    Normal = b'N',
    Quiesce = b'Q',
}

static STATE: AtomicU8 = AtomicU8::new(State::Initializing as u8);

pub fn current() -> State {
    match STATE.load(Ordering::Relaxed) {
        b'N' => State::Normal,
        b'Q' => State::Quiesce,
        _ => State::Initializing,
    }
}

pub fn finish_initialization() {
    let _ = STATE.compare_exchange(
        State::Initializing as u8,
        State::Normal as u8,
        Ordering::Relaxed,
        Ordering::Relaxed,
    );
}

pub(super) fn begin_quiesce() -> bool {
    STATE.swap(State::Quiesce as u8, Ordering::Relaxed) != State::Quiesce as u8
}

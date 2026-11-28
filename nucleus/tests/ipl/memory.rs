// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use core::{
    ffi::{c_int, c_void},
    hint::black_box,
    ptr,
};

unsafe extern "C" {
    fn memcpy(dest: *mut c_void, source: *const c_void, len: usize) -> *mut c_void;
    fn memmove(dest: *mut c_void, source: *const c_void, len: usize) -> *mut c_void;
    fn memset(dest: *mut c_void, value: c_int, len: usize) -> *mut c_void;
    fn memcmp(lhs: *const c_void, rhs: *const c_void, len: usize) -> c_int;
    fn bcmp(lhs: *const c_void, rhs: *const c_void, len: usize) -> c_int;
}

const LENGTHS: [usize; 12] = [0, 1, 2, 7, 8, 255, 256, 257, 511, 512, 513, 4097];
const CAPACITY: usize = 4352;

fn pattern(index: usize) -> u8 {
    (index ^ (index >> 8)) as u8
}

pub fn run() {
    type Copy = unsafe extern "C" fn(*mut c_void, *const c_void, usize) -> *mut c_void;
    type Fill = unsafe extern "C" fn(*mut c_void, c_int, usize) -> *mut c_void;
    type Compare = unsafe extern "C" fn(*const c_void, *const c_void, usize) -> c_int;

    // Take the actual ABI entry points, including for zero-length calls.
    let copy = black_box(memcpy as Copy);
    let move_bytes = black_box(memmove as Copy);
    let fill = black_box(memset as Fill);
    let compare = black_box(memcmp as Compare);
    let compare_equal = black_box(bcmp as Compare);

    unsafe {
        assert_eq!(copy(ptr::null_mut(), ptr::null(), 0), ptr::null_mut());
        assert_eq!(move_bytes(ptr::null_mut(), ptr::null(), 0), ptr::null_mut());
        assert_eq!(fill(ptr::null_mut(), -1, 0), ptr::null_mut());
        assert_eq!(compare(ptr::null(), ptr::null(), 0), 0);
    }

    let source: [u8; CAPACITY] = core::array::from_fn(pattern);
    let mut buffer = [0u8; CAPACITY];
    for len in LENGTHS {
        buffer.fill(0x5a);
        let dest = unsafe { buffer.as_mut_ptr().add(3).cast() };
        let input = unsafe { source.as_ptr().add(1).cast() };
        assert_eq!(unsafe { copy(dest, input, len) }, dest);
        for (i, &byte) in buffer.iter().enumerate() {
            assert_eq!(
                byte,
                if (3..3 + len).contains(&i) {
                    pattern(i - 2)
                } else {
                    0x5a
                }
            );
        }
        assert_eq!(unsafe { compare(dest, input, len) }, 0);
        assert_eq!(unsafe { compare_equal(dest, input, len) }, 0);
        if len != 0 {
            buffer[2 + len] ^= 0x80;
            let dest = unsafe { buffer.as_ptr().add(3).cast() };
            let expected = buffer[2 + len].cmp(&source[len]) as c_int;
            assert_eq!(unsafe { compare(dest, input, len) }.signum(), expected);
            assert_eq!(unsafe { compare(input, dest, len) }.signum(), -expected);
            assert_ne!(unsafe { compare_equal(dest, input, len) }, 0);
        }

        for value in [0, 0x100, 0x1a5, -1] {
            buffer.fill(0x5a);
            let dest = unsafe { buffer.as_mut_ptr().add(3).cast() };
            assert_eq!(unsafe { fill(dest, value, len) }, dest);
            for (i, &byte) in buffer.iter().enumerate() {
                assert_eq!(
                    byte,
                    if (3..3 + len).contains(&i) {
                        value as u8
                    } else {
                        0x5a
                    }
                );
            }
        }

        for (from, to) in [(1, 1), (1, 2), (2, 1), (3, 20), (20, 3), (1, 129), (129, 1)] {
            buffer = source;
            let base = buffer.as_mut_ptr();
            let input = unsafe { base.add(from).cast() };
            let dest = unsafe { base.add(to).cast() };
            assert_eq!(unsafe { move_bytes(dest, input, len) }, dest);
            for (i, &byte) in buffer.iter().enumerate() {
                let source_index = if (to..to + len).contains(&i) {
                    i - to + from
                } else {
                    i
                };
                assert_eq!(byte, pattern(source_index));
            }
        }
    }
}

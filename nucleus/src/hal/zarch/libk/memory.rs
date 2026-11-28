// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::hal::zarch::cpu::{facility::Facility, percpu};
use core::{arch::global_asm, ffi::c_void};

global_asm!(
    include_str!("memory.S"),
    copy_forward = sym copy_forward,
    copy_backward = sym copy_backward,
    copy_right_to_left = sym copy_right_to_left,
);

unsafe extern "C" {
    fn copy_forward(dest: *mut c_void, source: *const c_void, len: usize) -> *mut c_void;
    fn copy_backward(dest: *mut c_void, source: *const c_void, len: usize) -> *mut c_void;
    fn copy_right_to_left(dest: *mut c_void, source: *const c_void, len: usize) -> *mut c_void;
}

/// The source and destination must be valid for `len` bytes. Overlap is
/// supported. The caller supplies the synchronization for shared storage.
#[unsafe(no_mangle)]
unsafe extern "C" fn memmove(dest: *mut c_void, source: *const c_void, len: usize) -> *mut c_void {
    if len == 0 || core::ptr::eq(dest, source) {
        return dest;
    }

    let distance = dest.addr().wrapping_sub(source.addr());
    unsafe {
        if distance >= len {
            // MVC runs left to right and also permits overlap in this direction.
            copy_forward(dest, source, len)
        } else if percpu::current().is_some_and(|cpu| cpu.facilities.has(Facility::MiscInstExt3)) {
            copy_right_to_left(dest, source, len)
        } else {
            copy_backward(dest, source, len)
        }
    }
}

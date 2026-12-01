// SPDX-License-Identifier: Apache-2.0

#![no_std]
#![no_main]

mod control;
mod supervisor;

use affine_abi::{
    bootstrap::{MANIFEST_BYTES, Manifest},
    object::Handle,
    status::StatusCode,
};
use affine_zx::syscall;
use core::panic::PanicInfo;

#[unsafe(no_mangle)]
extern "C" fn _start(pool: u64, _: u64, _: u64, _: u64, manifest: u64) -> ! {
    // The IPL ABI supplies a mapped, read-only manifest page.
    let bytes = unsafe { &*(manifest as *const [u8; MANIFEST_BYTES]) };
    let result = Manifest::parse(bytes)
        .ok_or(StatusCode::INVALID_ARGUMENT)
        .and_then(|manifest| supervisor::run(Handle::from_raw(pool), &manifest));
    syscall::exit(result.err().map_or(0, |status| u64::from(status.raw())))
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    syscall::exit(u64::from(StatusCode::INTERNAL_FAILURE.raw()))
}

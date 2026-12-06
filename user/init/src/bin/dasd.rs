// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#![no_std]
#![no_main]

use affine_uf::{
    device::{CSS_DMA_MAX, EckdRead, EckdReadRecords},
    fault::REPLY_TOKEN_BIT,
    object::Handle,
    status::StatusCode,
    syscall::{DEVICE_FENCE, PORT_RECV, PORT_REPLY, REPLY_DETACH, REPLY_SEND, TIME_NOW},
};
use affine_uf::{css, dasd::ReadRecords, syscall};
use core::panic::PanicInfo;

const COMPLETION_BADGE: u64 = 1;
const REPLY_SLOT: u64 = 4;
const TRANSFER_TIMEOUT_NS: u64 = if cfg!(feature = "css-stress") {
    10_000_000_000
} else {
    750_000_000
};
const COMPLETION_WAIT_NS: u64 = 2_000_000_000;

fn wait_deadline() -> Result<u64, StatusCode> {
    syscall::call(TIME_NOW, Handle::from_raw(0), [0; 4])
        .map(|[now, ..]| now.saturating_add(COMPLETION_WAIT_NS))
}

#[unsafe(link_section = ".text.entry")]
#[unsafe(no_mangle)]
extern "C" fn child_entry(port: u64, completion: u64, device: u64, buffer: u64, len: u64) -> ! {
    if cfg!(feature = "css-stress") && port == 0 {
        // The supervisor holds the fault reply while it closes the Task
        // with the other member's transfer still outstanding.
        unsafe {
            core::arch::asm!(
                "lg %r0,0({address})",
                address = in(reg_addr) buffer,
                out("r0") _,
                options(nostack, readonly),
            );
        }
        syscall::exit(0);
    }
    let device = Handle::from_raw(device);
    let status = serve(
        port,
        Handle::from_raw(completion),
        device,
        Handle::from_raw(buffer),
        len,
    );
    let _ = syscall::call(DEVICE_FENCE, device, [0; 4]);
    syscall::exit(u64::from(status.err().unwrap_or(StatusCode::OK).raw()))
}

fn serve(
    port: u64,
    completion: Handle,
    device: Handle,
    buffer: Handle,
    len: u64,
) -> Result<(), StatusCode> {
    if !(1..=CSS_DMA_MAX).contains(&len) {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    css::bind_3390(
        device,
        completion,
        COMPLETION_BADGE,
        TRANSFER_TIMEOUT_NS,
        wait_deadline()?,
    )?;
    let binding = css::map_from_device(device, buffer, 0, len)?;
    loop {
        let [operation, address, count, reply] = syscall::call_registers(PORT_RECV, port, [0; 4])?;
        if reply == 0 || reply & REPLY_TOKEN_BIT != 0 {
            continue;
        }
        let request = (|| {
            let read = ReadRecords::from_words([operation, address, count])?;
            if u64::from(read.total()?) > len {
                return Err(StatusCode::INVALID_ADDRESS);
            }
            Ok(read)
        })();
        let read = match request {
            Ok(read) => read,
            Err(error) => {
                finish_reply(PORT_REPLY, Handle::from_raw(reply), Err(error))?;
                continue;
            }
        };
        // Receiving on the completion Port requires the Thread to have
        // no inline reply. Teardown closes the detached reply if we die.
        let reply = match syscall::call_registers(REPLY_DETACH, reply, [REPLY_SLOT, 0, 0, 0]) {
            Ok([handle, ..]) => Handle::from_raw(handle),
            Err(StatusCode::CALL_CANCELLED) => {
                finish_reply(
                    PORT_REPLY,
                    Handle::from_raw(reply),
                    Err(StatusCode::CALL_CANCELLED),
                )?;
                continue;
            }
            Err(error) => return Err(error),
        };
        let request = EckdRead {
            binding,
            offset: 0,
            cylinder: read.read.cylinder,
            head: read.read.head,
            record: read.read.record,
            count: read.read.count,
        };
        let submission = if read.records == 1 {
            css::read_3390(device, request, TRANSFER_TIMEOUT_NS)
        } else {
            css::read_3390_records(
                device,
                EckdReadRecords {
                    read: request,
                    records: read.records,
                },
                TRANSFER_TIMEOUT_NS,
            )
        };
        let result = match submission {
            Ok(ticket) => css::receive(
                completion,
                device,
                ticket,
                COMPLETION_BADGE,
                wait_deadline()?,
            )?
            .map(|[bytes, ..]| bytes),
            Err(error) => Err(error),
        };
        finish_reply(REPLY_SEND, reply, result)?;
        if matches!(
            result,
            Err(StatusCode::UNKNOWN_OUTCOME | StatusCode::NOT_QUIESCENT)
        ) {
            return result.map(|_| ());
        }
    }
}

fn finish_reply(
    selector: u64,
    reply: Handle,
    result: Result<u64, StatusCode>,
) -> Result<(), StatusCode> {
    let words = match result {
        Ok(bytes) => [0, bytes, 0, 0],
        Err(error) => [u64::from(error.raw()), 0, 0, 0],
    };
    match syscall::call(selector, reply, words) {
        Ok(_) | Err(StatusCode::CALL_CANCELLED | StatusCode::REPLY_CLOSED) => Ok(()),
        Err(error) => Err(error),
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo<'_>) -> ! {
    syscall::exit(u64::MAX)
}

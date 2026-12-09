// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#![no_std]
#![no_main]

#[path = "child/dasd.rs"]
mod dasd;
#[path = "../workload.rs"]
mod workload;

use affine_uf::ipc::{MESSAGE_HEADER_BYTES, MESSAGE_TRANSFER_BYTES, MessageHeader};
use affine_uf::{
    object::{Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        self,         FUTEX_WAIT, FUTEX_WAKE, OBJ_INFO, PORT_CALL, PORT_CALL_INFO, PORT_CALL_RECORD,
        PORT_MESSAGE, PORT_RECV, PORT_RECV_RECORD, PORT_REPLY, PORT_REPLY_RECV, PORT_SEND, REPLY_DETACH, REPLY_SEND, SIGNAL_ARM,
        SIGNAL_LABEL, SIGNAL_POOL_BIT, SIGNAL_WAIT, TIME_NOW,
    },
};
use workload::*;

const CHILD_EXIT: u64 = CHILD_SUCCESS;

const PRIVATE_VALUE: u64 = 0x5555_6666_7777_8888;

#[unsafe(link_section = ".text.entry")]
#[unsafe(no_mangle)]
extern "C" fn child_entry(mode: u64, port: u64, deadline: u64, control: u64) -> ! {
    if matches!(mode, DASD_READ | DASD_SERVER_GONE) {
        let result = dasd::read(mode, Handle::from_raw(port), deadline, control);
        syscall::exit(result.map_or_else(|status| u64::from(status.raw()), |_| CHILD_EXIT));
    }
    if mode == PAGE_FAULT {
        unsafe {
            core::arch::asm!(
                "lg %r0,0({page})",
                page = in(reg_addr) FAULT_PAGE,
                out("r0") _,
                options(nostack, readonly),
            );
        }
        syscall::exit(CHILD_EXIT);
    }
    if mode == SECONDARY_PAGE_FAULT {
        unsafe {
            core::arch::asm!(
                "lghi %r0,1",
                "sar %a1,%r0",
                "sacf 256",
                "lg %r0,0(%r1)",
                "sacf 0",
                "lghi %r0,0",
                "sar %a1,%r0",
                in("r1") FAULT_PAGE,
                out("r0") _,
                options(nostack, readonly),
            );
        }
        syscall::exit(CHILD_EXIT);
    }
    if mode == PROTECTION_FAULT {
        let value = PRIVATE_VALUE;
        unsafe {
            core::arch::asm!(
                "stg {value},0({page})",
                value = in(reg) value,
                page = in(reg_addr) FAULT_PAGE,
                options(nostack),
            );
        }
        if deadline != 0 {
            let private: u64;
            let shared: u64;
            unsafe {
                core::arch::asm!(
                    "lg {shared},0({alias})",
                    "lg {private},0({page})",
                    alias = in(reg_addr) deadline,
                    page = in(reg_addr) FAULT_PAGE,
                    private = out(reg) private,
                    shared = out(reg) shared,
                    options(nostack, readonly),
                );
            }
            if private != value || shared != SHARED_VALUE {
                syscall::exit(0xBADF);
            }
        }
        syscall::exit(CHILD_EXIT);
    }
    if mode == INSTRUCTION_FAULT {
        unsafe { core::arch::asm!(".short 0", options(nostack, nomem)) };
        syscall::exit(CHILD_EXIT);
    }
    if mode == DROP_FAULT {
        let Ok([_, _, _, token]) = syscall::call_registers(PORT_RECV, port, [0; 4]) else {
            syscall::exit(0xBADF);
        };
        if token & affine_uf::fault::REPLY_TOKEN_BIT == 0 {
            syscall::exit(0xBADF);
        }
        syscall::exit(CHILD_EXIT);
    }
    if mode == WAITER {
        if !matches!(
            syscall::call(FUTEX_WAKE, Handle::from_raw(port), [0, 1, 0, 0]),
            Err(StatusCode::MISSING_RIGHT)
        ) || syscall::call_registers(FUTEX_WAIT, port, [0; 4]).is_err()
        {
            syscall::exit(0xBAF0);
        }
        let shared: u64;
        // The pager installed an aligned word at the supplied address.
        unsafe {
            core::arch::asm!(
                "lg {shared},0({address})",
                shared = out(reg) shared,
                address = in(reg_addr) deadline,
                options(nostack, readonly, preserves_flags),
            );
        }
        if shared != PUBLISHED {
            syscall::exit(0xBAF1);
        }
        syscall::exit(CHILD_EXIT);
    }
    if matches!(
        mode,
        CALL_WITHOUT_SERVER | CALL_WITHOUT_RECEIVER | CALL_REVOKED
    ) {
        let expected = match mode {
            CALL_WITHOUT_SERVER => StatusCode::SERVER_GONE,
            CALL_WITHOUT_RECEIVER => StatusCode::PEER_CLOSED,
            _ => StatusCode::CAP_REVOKED,
        };
        let [a, b, c] = CHILD_REQUEST;
        if !matches!(
            syscall::call_registers(PORT_CALL, port, [a, b, c, 0]),
            Err(status) if status.raw() == expected.raw()
        ) {
            syscall::exit(0xBAF3);
        }
        syscall::exit(CHILD_EXIT);
    }
    if mode == HOLD_TASK_REPLY {
        let Ok([a, b, c, token]) = syscall::call_registers(PORT_RECV, port, [0; 4]) else {
            syscall::exit(0xBAC0);
        };
        if [a, b, c] != CHILD_REQUEST
            || syscall::call_registers(REPLY_DETACH, token, [2, 0, 0, 0]).is_err()
            || syscall::call_registers(PORT_SEND, deadline, [TASK_REPLY_HELD, 0, 0, 0]).is_err()
        {
            syscall::exit(0xBAC0);
        }
        let _ = syscall::call_registers(PORT_RECV, port, [0; 4]);
        syscall::exit(0xBAC1);
    }
    if mode == DETACHED_SERVER {
        let [a, b, c] = CHILD_REPLY;
        if syscall::call_registers(REPLY_SEND, port, [a, b, c, 0]).is_err()
            || !matches!(
                syscall::call_registers(REPLY_SEND, port, [0; 4]),
                Err(StatusCode::INVALID_HANDLE)
            )
        {
            syscall::exit(0xBAF4);
        }
        syscall::exit(CHILD_EXIT);
    }
    if mode == SEND_MESSAGE {
        let [a, b] = MESSAGE_WORDS;
        if syscall::call_registers(PORT_SEND, port, [a, b, 0, deadline]).is_err() {
            syscall::exit(0xBAF5);
        }
        syscall::exit(CHILD_EXIT);
    }
    if mode == RECEIVE_MESSAGE {
        let result = syscall::call_registers(PORT_RECV, port, [0; 4]);
        match result {
            Ok([a, b, badge, PORT_MESSAGE]) if [a, b] == MESSAGE_WORDS && badge == deadline => {}
            _ => syscall::exit(0xBAF6),
        }
        syscall::exit(CHILD_EXIT);
    }
    if mode == CALL_RECORD || mode == CALL_LEND {
        let mut record = [0; MESSAGE_HEADER_BYTES + MESSAGE_TRANSFER_BYTES];
        if (MessageHeader {
            label: 0xAFF2,
            word_count: 0,
            transfer_count: 0,
            badge: 0,
            reserved: 0,
        })
        .encode(&mut record)
        .is_none()
        {
            syscall::exit(0xBAFE);
        }
        if deadline != 0 {
            record[12..16].copy_from_slice(&1_u32.to_be_bytes());
            let transfer = &mut record[MESSAGE_HEADER_BYTES..];
            transfer[..8].copy_from_slice(&deadline.to_be_bytes());
            if mode == CALL_LEND {
                transfer[8..12].copy_from_slice(
                    &(Rights::READ | Rights::WRITE | Rights::WINDOW)
                        .bits()
                        .to_be_bytes(),
                );
                transfer[12..16]
                    .copy_from_slice(&(affine_uf::ipc::TransferMode::Lend as u32).to_be_bytes());
                transfer[24..32].copy_from_slice(&4096_u64.to_be_bytes());
            } else {
                transfer[8..12]
                    .copy_from_slice(&(Rights::READ | Rights::QUERY).bits().to_be_bytes());
            }
        }
        let length = if deadline == 0 {
            MESSAGE_HEADER_BYTES
        } else {
            MESSAGE_HEADER_BYTES + MESSAGE_TRANSFER_BYTES
        };
        match (
            mode,
            deadline,
            syscall::call_registers(
                PORT_CALL_RECORD,
                port,
                [record.as_ptr().addr() as u64, length as u64, 0, 0],
            ),
        ) {
            (CALL_RECORD, _, Ok([0, 0, 0, 0])) if control == 0 => syscall::exit(CHILD_EXIT),
            (CALL_RECORD, _, Err(status)) if u64::from(status.raw()) == control => {
                syscall::exit(CHILD_EXIT)
            }
            (CALL_LEND, _, Err(StatusCode::CANCELLED)) => syscall::exit(CHILD_EXIT),
            _ => syscall::exit(0xBAFF),
        }
    }
    if mode == RECEIVE_LEND {
        receive_lend(port, deadline, control);
    }
    if matches!(
        mode,
        RECEIVE_RECORD | RECEIVE_RECORD_BAD_SLOTS
    ) {
        let mut message = [0; affine_uf::ipc::MESSAGE_RECORD_MAX_BYTES];
        let mut slots = [0_u8; 16];
        slots[0..4].copy_from_slice(&1_u32.to_be_bytes());
        let second_slot: u32 = if mode == RECEIVE_RECORD_BAD_SLOTS {
            1
        } else {
            2
        };
        slots[4..8].copy_from_slice(&second_slot.to_be_bytes());
        let result = syscall::call_registers(
            PORT_RECV_RECORD,
            port,
            [
                message.as_mut_ptr().addr() as u64,
                message.len() as u64,
                slots.as_ptr().addr() as u64,
                0,
            ],
        );
        if mode == RECEIVE_RECORD_BAD_SLOTS {
            if result != Err(StatusCode::BUSY) {
                syscall::exit(0xBAF9);
            }
            syscall::exit(CHILD_EXIT);
        }
        let Ok([0, 0, 0, token]) = result else {
            syscall::exit(0xBAFA);
        };
        const RECORD_LENGTH: usize = MESSAGE_HEADER_BYTES + 8 + 2 * MESSAGE_TRANSFER_BYTES;
        let Some(record) = affine_uf::ipc::MessageView::decode(&message[..RECORD_LENGTH]) else {
            syscall::exit(0xBAFB);
        };
        let mut transfers = record.transfers();
        let Some(Some(first_transfer)) = transfers.next() else {
            syscall::exit(0xBAFC);
        };
        let Some(Some(second_transfer)) = transfers.next() else {
            syscall::exit(0xBAFC);
        };
        let Ok([kind, rights, incarnation]) =
            syscall::call(OBJ_INFO, first_transfer.handle, [0; 4])
        else {
            syscall::exit(0xBAFD);
        };
        let Ok([second_kind, second_rights, second_incarnation]) =
            syscall::call(OBJ_INFO, second_transfer.handle, [0; 4])
        else {
            syscall::exit(0xBAFD);
        };
        if record.header().label != 0xAFF1
            || record.header().badge != 0
            || record.header().transfer_count != 2
            || first_transfer.handle != Handle::new(1, 1)
            || first_transfer.rights != (Rights::READ | Rights::QUERY)
            || second_transfer.handle != Handle::new(2, 1)
            || second_transfer.rights != (Rights::READ | Rights::QUERY)
            || kind != ObjectType::Region as u64
            || rights != u64::from((Rights::READ | Rights::QUERY).bits())
            || incarnation == 0
            || second_kind != ObjectType::Region as u64
            || second_rights != u64::from((Rights::READ | Rights::QUERY).bits())
            || second_incarnation == 0
            || u64::from_be_bytes(message[32..40].try_into().unwrap()) != 0x1234_5678_9ABC_DEF0
            || syscall::call_registers(PORT_REPLY, token, [0; 4]).is_err()
        {
            syscall::exit(0xBAFD);
        }
        syscall::exit(CHILD_EXIT);
    }
    if mode == WAIT_SIGNAL_REARM || mode == WAIT_SIGNAL_CANCEL {
        let expected = if mode == WAIT_SIGNAL_REARM {
            StatusCode::REARMED
        } else {
            StatusCode::CANCELLED
        };
        match syscall::call_registers(SIGNAL_WAIT, port, [0; 4]) {
            Err(status) if status.raw() == expected.raw() => {}
            _ => syscall::exit(0xBAF7),
        }
        syscall::exit(CHILD_EXIT);
    }
    if mode == RECEIVE_POOL_THRESHOLD {
        match syscall::call_registers(PORT_RECV, port, [0; 4]) {
            Ok([SIGNAL_LABEL, badge, SIGNAL_POOL_BIT, 0]) if badge == deadline => {}
            _ => syscall::exit(0xBAF8),
        }
        syscall::exit(CHILD_EXIT);
    }
    if mode == ECHO || mode == ECHO_REPLY_RECEIVE {
        echo(port, mode == ECHO_REPLY_RECEIVE);
    }
    if mode == ARM_SIGNAL {
        let Ok([now, ..]) = syscall::call_registers(TIME_NOW, 0, [0; 4]) else {
            syscall::exit(0xBADD);
        };
        if syscall::call_registers(SIGNAL_ARM, port, [now + 10_000_000, 0, 0, 0]).is_err() {
            syscall::exit(0xBADE);
        }
        syscall::exit(CHILD_EXIT);
    }
    if mode == RECEIVE_SIGNAL {
        let Ok([now, ..]) = syscall::call_registers(TIME_NOW, 0, [0; 4]) else {
            syscall::exit(0xBADC);
        };
        if !matches!(
            syscall::call_registers(PORT_RECV, port, [0, 0, 0, now + 10_000_000]),
            Err(StatusCode::TIMED_OUT)
        ) {
            syscall::exit(0xBADC);
        }
        if let Ok([label, badge, bits, token]) = syscall::call_registers(PORT_RECV, port, [0; 4])
            && label == SIGNAL_LABEL
            && badge == SIGNAL_BADGE
            && bits == SIGNAL_BITS
            && token == 0
        {
            syscall::exit(CHILD_EXIT);
        }
        syscall::exit(0xBADA);
    }
    if mode == TWO_CALLS {
        for _ in 0..2 {
            let [a, b, c] = CHILD_REQUEST;
            match syscall::call_registers(PORT_CALL, port, [a, b, c, 0]) {
                Ok([a, b, c, 0])
                    if a == CHILD_REPLY[0] && b == CHILD_REPLY[1] && c == CHILD_REPLY[2] => {}
                _ => syscall::exit(0xBADB),
            }
        }
        syscall::exit(CHILD_EXIT);
    }
    if mode == SPIN {
        if port != 0
            && syscall::call_registers(PORT_SEND, port, [deadline, control, 0, 0]).is_err()
        {
            syscall::exit(0xBAE0);
        }
        loop {
            core::hint::spin_loop();
        }
    }
    if mode == EXIT {
        syscall::exit(deadline);
    }
    if mode == REPLY || mode == EXIT_WITHOUT_REPLY {
        let Ok([a, b, c, token]) = syscall::call_registers(PORT_RECV, port, [0; 4]) else {
            syscall::exit(0xBAD1)
        };
        if a != CHILD_REQUEST[0] || b != CHILD_REQUEST[1] || c != CHILD_REQUEST[2] || token == 0 {
            syscall::exit(0xBAD2);
        }
        match syscall::call_registers(PORT_CALL_INFO, token, [0; 4]) {
            Ok([badge, 0, 0, 0]) if badge == deadline => {}
            _ => syscall::exit(0xBAF2),
        }
        if mode == REPLY {
            if syscall::call_registers(PORT_REPLY, token, [c, b, a, 0]).is_err() {
                syscall::exit(0xBAD3);
            }
            if !matches!(
                syscall::call_registers(PORT_REPLY, token, [0; 4]),
                Err(StatusCode::REPLY_CLOSED)
            ) {
                syscall::exit(0xBAD4);
            }
        }
        syscall::exit(CHILD_EXIT);
    }
    if mode == CALL_CANCEL_THEN_RETRY || mode == CALL_TIMEOUT_THEN_RETRY {
        let [a, b, c] = CHILD_REQUEST;
        let first = syscall::call_registers(PORT_CALL, port, [a, b, c, deadline]);
        let expected = if mode == CALL_CANCEL_THEN_RETRY {
            StatusCode::CANCELLED
        } else {
            StatusCode::REPLY_TIMEOUT
        };
        match first {
            Err(status) if status == expected => {}
            _ => syscall::exit(0xBAD6),
        }
    }
    let [a, b, c] = CHILD_REQUEST;
    let result = syscall::call_registers(PORT_CALL, port, [a, b, c, 0]);
    if let Ok([a, b, c, token]) = result
        && (mode == CALL || mode == CALL_CANCEL_THEN_RETRY || mode == CALL_TIMEOUT_THEN_RETRY)
        && a == CHILD_REPLY[0]
        && b == CHILD_REPLY[1]
        && c == CHILD_REPLY[2]
        && token == 0
    {
        syscall::exit(CHILD_EXIT)
    }
    syscall::exit(0xBAD5)
}

#[inline(never)]
fn echo(port: u64, fused: bool) -> ! {
    let receive = || syscall::call_registers(PORT_RECV, port, [0; 4]);
    let mut request = receive();
    let count = BENCH_WARMUP + BENCH_ROUNDS * BENCH_BATCHES as u64;
    for remaining in (0..count).rev() {
        let Ok([a, b, c, token]) = request else {
            syscall::exit(0xBAD8);
        };
        if fused && remaining != 0 {
            request = syscall::call_registers(PORT_REPLY_RECV, token, [c, b, a, port]);
        } else {
            if syscall::call_registers(PORT_REPLY, token, [c, b, a, 0]).is_err() {
                syscall::exit(0xBAD9);
            }
            if remaining != 0 {
                request = receive();
            }
        }
    }
    syscall::exit(CHILD_EXIT)
}

fn receive_lend(port: u64, scenario: u64, control: u64) -> ! {
    use affine_uf::ipc::CapabilityTransfer;
    use affine_uf::syscall::{CAP_REVOKE, REPLY_DETACH, THREAD_YIELD, WINDOW_INFO};
    use affine_uf::ipc::ReplyToken;

    let mut record = [0; MESSAGE_HEADER_BYTES + MESSAGE_TRANSFER_BYTES];
    let output = if scenario == LEND_FAULT_OUTPUT {
        0x0000_7FFF_FFFF_F000
    } else {
        record.as_mut_ptr().addr() as u64
    };
    let result =
        syscall::call_registers(PORT_RECV_RECORD, port, [output, record.len() as u64, 0, 0]);
    let view = |slot| syscall::call_registers(WINDOW_INFO, slot, [0; 4]);
    match (scenario, result) {
        (LEND_NO_SLOT, Err(StatusCode::NO_WINDOW_SLOT))
        | (LEND_FAULT_OUTPUT, Err(StatusCode::FAULT)) => {
            if view(0) == Err(StatusCode::INVALID_HANDLE) {
                syscall::exit(CHILD_EXIT);
            }
        }
        (_, Ok([0, 0, 0, token])) => {
            let Some(reply) = ReplyToken::from_raw(token) else {
                syscall::exit(0xBAE0);
            };
            let Some(transfer) = CapabilityTransfer::decode(&record[MESSAGE_HEADER_BYTES..]) else {
                syscall::exit(0xBAE1);
            };
            let Ok(window) = reply.lend(transfer) else {
                syscall::exit(0xBAE2);
            };
            let slot = window.slot();
            if slot != 0 || window.write(0, &LEND_DATA).is_err() {
                syscall::exit(0xBAE3);
            }
            if scenario == LEND_EXIT {
                syscall::exit(CHILD_EXIT);
            }
            if syscall::call_registers(REPLY_DETACH, token, [1, 0, 0, 0]) != Err(StatusCode::BUSY) {
                syscall::exit(0xBAE4);
            }
            if scenario == LEND_REVOKE
                && syscall::call(CAP_REVOKE, Handle::new(1, 1), [0; 4]).is_err()
            {
                syscall::exit(0xBAE8);
            }
            if matches!(scenario, LEND_TIMEOUT | LEND_REVOKE | LEND_CANCEL) {
                if scenario == LEND_CANCEL {
                    if syscall::call_registers(PORT_CALL, control, [0; 4]) != Ok([0; 4]) {
                        syscall::exit(0xBAE9);
                    }
                } else {
                    while view(slot).is_ok() {
                        let _ = syscall::call_registers(THREAD_YIELD, 0, [0; 4]);
                    }
                }
                if syscall::call_registers(PORT_REPLY, token, [0; 4])
                    != Err(StatusCode::CALL_CANCELLED)
                {
                    syscall::exit(0xBAE5);
                }
            } else if scenario != LEND_REPLY || affine_uf::ipc::port_reply(reply).is_err() {
                syscall::exit(0xBAE6);
            }
            if view(slot) == Err(StatusCode::INVALID_HANDLE) {
                syscall::exit(CHILD_EXIT);
            }
        }
        _ => {}
    }
    syscall::exit(0xBAE7)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    syscall::exit(0xBAFF)
}

// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{create_port, launch_child, wait_for_child, workload::*};
use affine_uf::{
    machine::INTERFACE_VERSION,
    object::{Handle, Rights},
    status::StatusCode,
    syscall::{self,MACHINE_INFO, OBJ_CLOSE, PORT_CALL, SPACE_MAP, SPACE_UNMAP, THREAD_YIELD},
};
use affine_uf::window::Window;
use core::{arch::asm, hint::black_box, slice};

const ALIAS: u64 = 0x1_0000_0000;
const PAYLOAD: usize = 1024;
const OFFSET: u64 = 128;
const BOTH_OPERANDS_PRIMARY: u64 = 0x0001_0001;

#[derive(Clone, Copy)]
pub(super) struct Samples {
    pub median: u64,
    pub maximum: u64,
}

pub(super) struct Results {
    pub dispatch: [Samples; 2],
    pub ports: [Samples; 2],
    pub remote: Option<Samples>,
    pub art: Option<[Samples; 3]>,
}

pub(super) fn dispatch() -> Result<[Samples; 2], StatusCode> {
    let measure_call = |selector, expected| {
        measure(|rounds| {
            for _ in 0..rounds {
                let [value, ..] = syscall::call(selector, Handle::from_raw(0), [0; 4])?;
                if value != expected {
                    return Err(StatusCode::INTERNAL_FAILURE);
                }
            }
            Ok(())
        })
    };
    Ok([
        measure_call(MACHINE_INFO, u64::from(INTERFACE_VERSION))?,
        measure_call(THREAD_YIELD, 0)?,
    ])
}

pub(super) fn ports(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    budget: Handle,
    stack: u64,
    mode: u64,
) -> Result<Samples, StatusCode> {
    let port = create_port(funding, vacant)?;
    let server = launch_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        mode,
        Some((port, Rights::READ)),
        0,
    )?;
    let result = measure(|rounds| {
        for _ in 0..rounds {
            let [a, b, c] = CHILD_REQUEST;
            if syscall::call(PORT_CALL, port, [a, b, c, 0])? != CHILD_REPLY {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
        }
        Ok(())
    })?;
    wait_for_child(server)?;
    syscall::call(OBJ_CLOSE, server, [0; 4])?;
    syscall::call(OBJ_CLOSE, port, [0; 4])?;
    Ok(result)
}

pub(super) fn art(space: Handle, region: Handle, page: u64) -> Result<[Samples; 3], StatusCode> {
    if OFFSET + PAYLOAD as u64 > page {
        return Err(StatusCode::UNSUPPORTED);
    }
    let source: [u8; PAYLOAD] = core::array::from_fn(|i| (i ^ (i >> 8)) as u8);
    let mut writer = Window::bind(region, 0, 0, page, true).map_err(crate::art::status)?;
    writer.write(OFFSET, &source).map_err(crate::art::status)?;
    writer.unbind().map_err(crate::art::status)?;
    let mut window = Window::bind(region, 0, 0, page, false).map_err(crate::art::status)?;
    syscall::call(
        SPACE_MAP,
        space,
        [ALIAS, region.raw(), 0, u64::from(Rights::READ.bits())],
    )?;
    let mut output = [0; PAYLOAD];
    // All paths use the same backing and destination. The alias stays
    // mapped and no Thread modifies the Region while these reads run.
    let alias = unsafe { slice::from_raw_parts((ALIAS + OFFSET) as *const u8, PAYLOAD) };
    let art = measure_copy(&mut output, &source, |output| {
        window.read(OFFSET, output).map_err(crate::art::status)
    });
    let mapped = measure_copy(&mut output, &source, |output| {
        output.copy_from_slice(black_box(alias));
        Ok(())
    });
    let mapped_mvcos = measure_copy(&mut output, &source, |output| {
        let cc: u32;
        // ART verification includes MVCOS availability. Both operands
        // designate live 1024-byte ranges in the caller's primary Space.
        unsafe {
            asm!(
                ".machine push",
                ".machine z13",
                "mvcos 0({dst}),0({src}),{len}",
                ".machine pop",
                "ipm {cc}",
                "srl {cc},28",
                in("r0") BOTH_OPERANDS_PRIMARY,
                dst = in(reg_addr) output.as_mut_ptr(),
                src = in(reg_addr) alias.as_ptr(),
                len = in(reg) PAYLOAD as u64,
                cc = lateout(reg) cc,
                options(nostack),
            );
        }
        if cc & 3 != 0 {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        Ok(())
    });
    syscall::call(SPACE_UNMAP, space, [ALIAS, 0, 0, 0])?;
    window.unbind().map_err(crate::art::status)?;
    Ok([art?, mapped?, mapped_mvcos?])
}

fn measure_copy(
    output: &mut [u8; PAYLOAD],
    source: &[u8; PAYLOAD],
    mut read: impl FnMut(&mut [u8; PAYLOAD]) -> Result<(), StatusCode>,
) -> Result<Samples, StatusCode> {
    output.fill(0);
    measure(|rounds| {
        for _ in 0..rounds {
            read(black_box(output))?;
            if black_box(&*output) != source {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
        }
        Ok(())
    })
}

fn measure(mut batch: impl FnMut(u64) -> Result<(), StatusCode>) -> Result<Samples, StatusCode> {
    batch(BENCH_WARMUP)?;
    let mut samples = [0; BENCH_BATCHES];
    for sample in &mut samples {
        let start = tod()?;
        batch(BENCH_ROUNDS)?;
        let ticks = tod()?.wrapping_sub(start);
        if ticks > i64::MAX as u64 {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        *sample = ((u128::from(ticks) * 125) >> 9) as u64 / BENCH_ROUNDS;
    }
    samples.sort_unstable();
    Ok(Samples {
        median: samples[BENCH_BATCHES / 2],
        maximum: samples[BENCH_BATCHES - 1],
    })
}

fn tod() -> Result<u64, StatusCode> {
    let mut ticks = 0u64;
    let cc: u32;
    unsafe {
        asm!(
            "stck 0({ticks})",
            "ipm {cc}",
            "srl {cc},28",
            ticks = in(reg_addr) &mut ticks,
            cc = lateout(reg) cc,
            options(nostack),
        );
    }
    if cc & 3 != 0 {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(ticks)
}

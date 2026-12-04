// SPDX-License-Identifier: Apache-2.0

use super::{DEVICES_PER_PAGE, Devices, title};
use crate::protocol::{Color, Screen};
use affine_abi::{
    device::CssDeviceInfo,
    machine::{CpuSummary, ExecutionFlags, MachineInfo},
    object::Handle,
    status::StatusCode,
    syscall::{CPU_SUMMARY, MACHINE_INFO, MACHINE_INFO_WINDOW_LIMITS},
};
use affine_demo::{
    control::{NULL, now},
    evidence,
};
use affine_zx::syscall;

pub(super) fn machine(screen: &mut Screen) -> Result<(), StatusCode> {
    let cpu = CpuSummary::from_words(syscall::call(CPU_SUMMARY, NULL, [0; 4])?)
        .ok_or(StatusCode::INTERNAL_FAILURE)?;
    let info = runtime()?;
    let [windows, ..] = syscall::call(MACHINE_INFO, NULL, [MACHINE_INFO_WINDOW_LIMITS, 0, 0, 0])?;
    title(screen, b"LIVE MACHINE INFORMATION")?;
    screen.number(8, 5, "CPUS ONLINE        ", u64::from(cpu.online))?;
    screen.number(9, 5, "CPUS DISCOVERED    ", u64::from(cpu.discovered))?;
    screen.number(10, 5, "IPL CPU            ", u64::from(cpu.bsp))?;
    screen.number(11, 5, "BASE PAGE BYTES    ", info.base_page_bytes)?;
    screen.number(12, 5, "ART WINDOW SLOTS   ", windows)?;
    screen.number(13, 5, "UPTIME SECONDS     ", now()? / 1_000_000_000)?;
    let iep = info
        .execution
        .contains(ExecutionFlags::INSTRUCTION_EXECUTION_PROTECTION);
    screen.line(
        15,
        5,
        if iep {
            b"EXECUTE PROTECTION AVAILABLE"
        } else {
            b"EXECUTE PROTECTION UNAVAILABLE"
        },
        Color::White,
    )?;
    screen.line(
        16,
        5,
        b"CONSOLE AND DASD SERVICES USE IPL CPU.",
        Color::White,
    )
}

pub(super) fn inventory(
    screen: &mut Screen,
    supervisor: Handle,
    devices: Devices,
    first: u64,
) -> Result<(), StatusCode> {
    title(screen, b"IPL CHANNEL DEVICE INVENTORY")?;
    screen.line(
        8,
        5,
        b"SET  DEV   SCH   INS AVL OPR  DEMO ROLE",
        Color::Cyan,
    )?;
    let end = (first + DEVICES_PER_PAGE).min(devices.count);
    for (row, index) in (9..).zip(first..end) {
        let info =
            CssDeviceInfo::from_words(evidence::request(supervisor, evidence::DEVICE, index)?)
                .ok_or(StatusCode::INTERNAL_FAILURE)?;
        let role = match (info.set, info.device_number) {
            (0, device) if device == devices.console => "CONSOLE",
            (0, device) if device == devices.disk => "DASD",
            _ => "",
        };
        screen.format(
            row,
            5,
            if role.is_empty() {
                Color::White
            } else {
                Color::Green
            },
            format_args!(
                "{:1X}    {:04X}  {:04X}  {:02X}  {:02X}  {:02X}   {}",
                info.set,
                info.device_number,
                info.subchannel,
                info.installed_paths,
                info.available_paths,
                info.operational_paths,
                role,
            ),
        )?;
    }
    screen.format(
        17,
        5,
        Color::Cyan,
        format_args!(
            "DEVICES {}-{} OF {} / PREV  NEXT",
            first + 1,
            end,
            devices.count
        ),
    )
}

pub(super) fn version(screen: &mut Screen) -> Result<(), StatusCode> {
    let info = runtime()?;
    title(screen, b"VERSION AND RUNTIME")?;
    screen.format(
        8,
        5,
        Color::Green,
        format_args!("AFFINE DEMO VERSION {}", env!("CARGO_PKG_VERSION")),
    )?;
    let kernel_version = include_str!(env!(
        "AFFINE_DEMO_KERNEL_VERSION",
        "Build with cargo xtask demo"
    ));
    screen.format(
        9,
        5,
        Color::White,
        format_args!("PACKAGED KERNEL    {kernel_version}"),
    )?;
    screen.number(10, 5, "LIVE KERNEL ABI    ", info.version)?;
    screen.line(11, 5, b"TARGET             S390X / Z/ARCH", Color::White)?;
    let policy = if info
        .execution
        .contains(ExecutionFlags::ROOT_SIGNATURE_VERIFIED)
    {
        b"ROOT SIGNATURE VERIFIED".as_slice()
    } else if info.execution.contains(ExecutionFlags::DEVELOPMENT_ALLOWED) {
        b"ROOT DEVELOPMENT EXECUTION".as_slice()
    } else {
        b"ROOT SIGNATURE STATUS UNAVAILABLE".as_slice()
    };
    screen.line(13, 5, policy, Color::Cyan)?;
    if info
        .execution
        .contains(ExecutionFlags::ROOT_LAYOUT_VALIDATED)
    {
        screen.line(14, 5, b"ROOT ELF LAYOUT VALIDATED", Color::Green)?;
    }
    if info
        .execution
        .contains(ExecutionFlags::ROOT_BACKING_INITIALIZED)
    {
        screen.line(15, 5, b"ROOT IMAGE BACKING INITIALIZED", Color::Green)?;
    }
    Ok(())
}

fn runtime() -> Result<MachineInfo, StatusCode> {
    Ok(MachineInfo::from_words(syscall::call(
        MACHINE_INFO,
        NULL,
        [0; 4],
    )?))
}

// SPDX-License-Identifier: Apache-2.0

#![no_std]
#![no_main]

mod menu;
mod operator;
mod panels;
mod protocol;
mod terminal;

use affine_uf::{
    device::{CSS_3270_MAX, CSS_STATUS_ATTENTION, CSS_STATUS_DEVICE_END},
    object::Handle,
    status::StatusCode,
    syscall::PORT_SEND,
};
use affine_demo::{
    control::{self, now},
    evidence::{self, Samples},
};
use affine_uf::syscall;
use core::panic::PanicInfo;
use operator::{Action, Page};
use panels::{Notice, View};
use terminal::Terminal;

#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.entry")]
extern "C" fn _start(device: u64, completion: u64, supervisor: u64, storage: u64, _: u64) -> ! {
    let result = Terminal::open(Handle::from_raw(device), Handle::from_raw(completion)).and_then(
        |terminal| {
            interact(
                &terminal,
                Handle::from_raw(supervisor),
                Handle::from_raw(storage),
            )
        },
    );
    syscall::exit(result.err().map_or(0, |error| u64::from(error.raw())))
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    syscall::exit(u64::from(StatusCode::INTERNAL_FAILURE.raw()))
}

fn interact(terminal: &Terminal, supervisor: Handle, storage: Handle) -> Result<(), StatusCode> {
    let mut view = View::open(supervisor)?;
    view.draw(terminal, supervisor)?;
    let mut input = [0; CSS_3270_MAX];
    loop {
        let events = terminal.wait_events()?;
        if events & CSS_STATUS_ATTENTION == 0 {
            if events & CSS_STATUS_DEVICE_END != 0 {
                view.draw(terminal, supervisor)?;
            }
            continue;
        }
        let read = match terminal.read(&mut input) {
            Err(StatusCode::DEVICE_ERROR) => continue,
            result => result?,
        };
        let action = operator::input(read, view.page, view.menu);
        view.notice = Notice::message(b"");
        match action {
            Action::OpenMenu(menu) => view.menu = Some(menu),
            Action::CloseMenu => view.menu = None,
            Action::UnassignedKey => {
                view.notice = Notice::message(b"KEY NOT ASSIGNED. PRESS PF10 FOR MENUS.")
            }
            Action::InvalidCommand => {
                view.notice = Notice::message(b"COMMAND NOT RECOGNIZED. TYPE HELP.")
            }
            action => {
                view.menu = None;
                if execute(action, &mut view, terminal, supervisor, storage)? {
                    return View::goodbye(terminal);
                }
            }
        }
        view.draw(terminal, supervisor)?;
    }
}

fn execute(
    action: Action,
    view: &mut View,
    terminal: &Terminal,
    supervisor: Handle,
    storage: Handle,
) -> Result<bool, StatusCode> {
    match action {
        Action::Show(page) => view.page = page,
        Action::Next => view.scroll(true),
        Action::Previous => view.scroll(false),
        Action::Refresh => {}
        Action::Exit => return Ok(true),
        Action::ReadLabel => {
            view.page = Page::Storage;
            view.notice = Notice::result(
                evidence::action(supervisor, evidence::READ),
                b"RECORD READ AND VERIFIED.",
                b"READ FAILED. NO VALID LABEL RETURNED.",
            );
        }
        Action::TestAccess => {
            view.page = Page::Capabilities;
            view.notice = Notice::result(
                evidence::action(supervisor, evidence::DENY),
                b"KERNEL DENIED THE READ OF TRACK 1.",
                b"COULD NOT VERIFY OUT OF RANGE DENIAL.",
            );
        }
        Action::RestartDriver => {
            view.page = Page::Recovery;
            view.notice = Notice::result(
                evidence::action(supervisor, evidence::FAILOVER),
                b"DISK DRIVER REPLACED. VOLUME LABEL VERIFIED.",
                b"DISK DRIVER RESTART FAILED.",
            );
        }
        Action::InjectFailure => {
            view.page = Page::Recovery;
            view.notice = Notice::message(b"STARTING READ AND CHECKING DMA DURING DRIVER EXIT.");
            view.draw(terminal, supervisor)?;
            let result = interrupt_storage(supervisor, storage);
            view.notice = match result {
                Err(StatusCode::TIMED_OUT | StatusCode::WOULD_BLOCK) => {
                    Notice::message(b"NO DMA PIN OBSERVED. ARM HERCULES IODELAY AND RETRY.")
                }
                result => Notice::result(
                    result,
                    b"IN-FLIGHT CALL LOST. REPLACEMENT READ VERIFIED.",
                    b"IN-FLIGHT RECOVERY FAILED.",
                ),
            };
        }
        Action::Benchmark => {
            view.page = Page::Performance;
            view.notice = Notice::message(b"MEASURING PORT ROUND TRIPS AND CHANNEL READS.");
            view.draw(terminal, supervisor)?;
            view.notice = Notice::result(
                benchmark(supervisor).map(|samples| view.port_samples = Some(samples)),
                b"LATENCY SAMPLES CAPTURED ON THIS RUN.",
                b"BENCHMARK FAILED.",
            );
        }
        Action::RestartConsole => {
            report(supervisor, control::RESTART, 0)?;
            loop {
                terminal.wait_events()?;
            }
        }
        #[cfg(feature = "recovery-test")]
        Action::ProbeConsole => {
            report(supervisor, control::PROBE, terminal.probe()?)?;
            loop {
                terminal.wait_events()?;
            }
        }
        #[cfg(feature = "recovery-test")]
        Action::CrashConsole => unsafe {
            core::arch::asm!(".short 0", "0: j 0b", options(noreturn, nostack))
        },
        _ => return Err(StatusCode::INTERNAL_FAILURE),
    }
    Ok(false)
}

fn benchmark(supervisor: Handle) -> Result<Samples, StatusCode> {
    let samples = Samples::measure(|| {
        if evidence::request(supervisor, evidence::ECHO, 0xAFF1)? != [0xAFF1, 0, 0] {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        Ok(())
    })?;
    evidence::action(supervisor, evidence::BENCH)?;
    Ok(samples)
}

fn report(supervisor: Handle, operation: u64, detail: u64) -> Result<(), StatusCode> {
    syscall::call(
        PORT_SEND,
        supervisor,
        [operation, detail, 0, now()?.saturating_add(1_000_000_000)],
    )?;
    Ok(())
}

fn interrupt_storage(supervisor: Handle, storage: Handle) -> Result<(), StatusCode> {
    evidence::action(supervisor, evidence::ARM_FAULT)?;
    let result =
        evidence::LABEL_READ.call(storage, now()?.saturating_add(evidence::ACTION_TIMEOUT_NS));
    evidence::action(supervisor, evidence::FAULT_RESULT)?;
    if result == Err(StatusCode::SERVER_GONE) {
        Ok(())
    } else {
        Err(StatusCode::INTERNAL_FAILURE)
    }
}

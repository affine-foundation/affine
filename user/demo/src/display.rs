// SPDX-License-Identifier: Apache-2.0

#![no_std]
#![no_main]

mod control;
mod panels;
mod protocol;
mod terminal;

use affine_abi::{
    device::{CSS_3270_MAX, CSS_STATUS_ATTENTION, CSS_STATUS_DEVICE_END},
    object::Handle,
    status::StatusCode,
    syscall::PORT_SEND,
};
use affine_zx::syscall;
use control::now;
use core::panic::PanicInfo;
use panels::{Panel, View};
use terminal::Terminal;

#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.entry")]
extern "C" fn _start(
    device: u64,
    completion: u64,
    supervisor: u64,
    generation: u64,
    previous: u64,
) -> ! {
    let result = Terminal::open(Handle::from_raw(device), Handle::from_raw(completion)).and_then(
        |terminal| {
            interact(
                &terminal,
                Handle::from_raw(supervisor),
                generation,
                previous,
            )
        },
    );
    syscall::exit(result.err().map_or(0, |error| u64::from(error.raw())))
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    syscall::exit(u64::from(StatusCode::INTERNAL_FAILURE.raw()))
}

fn interact(
    terminal: &Terminal,
    supervisor: Handle,
    generation: u64,
    previous: u64,
) -> Result<(), StatusCode> {
    let mut view = View::new(generation, previous);
    view.draw(terminal)?;
    let mut input = [0; CSS_3270_MAX];
    loop {
        let events = terminal.wait_events()?;
        if events & CSS_STATUS_ATTENTION == 0 {
            if events & CSS_STATUS_DEVICE_END != 0 {
                view.draw(terminal)?;
            }
            continue;
        }
        let read = match terminal.read(&mut input) {
            Err(StatusCode::DEVICE_ERROR) => continue,
            result => result?,
        };
        view.notice = b"";
        match read.split_first() {
            Some((0xF1, _)) => view.panel = Panel::Home,
            Some((0xF2, _)) => view.panel = Panel::System,
            Some((0xF3, _)) => return View::goodbye(terminal),
            Some((0xF4, _)) => view.panel = Panel::Color,
            Some((0x7D, record)) => match command(record) {
                Command::Quit => return View::goodbye(terminal),
                Command::Info => view.panel = Panel::System,
                Command::Color => view.panel = Panel::Color,
                Command::Restart => {
                    report(supervisor, control::RESTART, 0)?;
                    loop {
                        terminal.wait_events()?;
                    }
                }
                #[cfg(feature = "recovery-test")]
                Command::Probe => {
                    let started = terminal.probe()?;
                    report(supervisor, control::PROBE, started)?;
                    loop {
                        terminal.wait_events()?;
                    }
                }
                Command::Next => view.panel = view.panel.next(),
                Command::Unknown => view.notice = b"UNKNOWN COMMAND. TRY INFO, COLOR, OR RESTART.",
            },
            Some((0x6D, _)) => {} // CLEAR requests a fresh screen.
            _ => view.notice = b"KEY NOT ASSIGNED. USE THE MENU ABOVE.",
        }
        view.draw(terminal)?;
    }
}

fn report(supervisor: Handle, operation: u64, detail: u64) -> Result<(), StatusCode> {
    syscall::call(
        PORT_SEND,
        supervisor,
        [operation, detail, 0, now()?.saturating_add(1_000_000_000)],
    )?;
    Ok(())
}

enum Command {
    Next,
    Info,
    Color,
    Restart,
    Quit,
    #[cfg(feature = "recovery-test")]
    Probe,
    Unknown,
}

fn command(record: &[u8]) -> Command {
    let field = match record {
        [] | [_, _] => return Command::Next,
        [_, _, 0x11, _, _, field @ ..] => field,
        _ => return Command::Unknown,
    };
    let mut command = [0; 12];
    let mut length = 0;
    for byte in field.iter().copied() {
        command[length] = match byte {
            0xC1..=0xC9 => b'A' + (byte - 0xC1),
            0xD1..=0xD9 => b'J' + (byte - 0xD1),
            0xE2..=0xE9 => b'S' + (byte - 0xE2),
            0x81..=0x89 => b'A' + (byte - 0x81),
            0x91..=0x99 => b'J' + (byte - 0x91),
            0xA2..=0xA9 => b'S' + (byte - 0xA2),
            0 | 0x40 => b' ',
            _ => return Command::Unknown,
        };
        length += 1;
        if length == command.len() {
            break;
        }
    }
    match command[..length].trim_ascii_end() {
        b"" => Command::Next,
        b"INFO" => Command::Info,
        b"COLOR" => Command::Color,
        b"RESTART" => Command::Restart,
        b"QUIT" => Command::Quit,
        #[cfg(feature = "recovery-test")]
        b"PROBE" => Command::Probe,
        _ => Command::Unknown,
    }
}

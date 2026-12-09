// SPDX-License-Identifier: Apache-2.0

mod operations;
mod system;

use crate::{
    menu::{self, Menu},
    operator::Page,
    protocol::{Color, Screen},
    terminal::Terminal,
};
use affine_demo::{
    control,
    evidence::{self, Samples},
};
use affine_uf::{fault::Flags, object::Handle, status::StatusCode};

const DEVICES_PER_PAGE: u64 = 8;

#[derive(Clone, Copy)]
pub struct Devices {
    count: u64,
    console: u16,
    disk: u16,
}

impl Devices {
    fn get(supervisor: Handle) -> Result<Self, StatusCode> {
        let [count, console, disk] = evidence::request(supervisor, evidence::DEVICES, 0)?;
        Ok(Self {
            count,
            console: u16::try_from(console).map_err(|_| StatusCode::INTERNAL_FAILURE)?,
            disk: u16::try_from(disk).map_err(|_| StatusCode::INTERNAL_FAILURE)?,
        })
    }
}

struct FaultSummary {
    instruction: Option<u64>,
    saved_instruction: u64,
    stack: u64,
    code: u16,
}

impl FaultSummary {
    fn get(supervisor: Handle) -> Result<Option<Self>, StatusCode> {
        let [header, _, generation] = evidence::request(supervisor, evidence::CONSOLE_FAULT, 0)?;
        if generation == 0 {
            return Ok(None);
        }
        let [instruction, _, syndrome] = evidence::request(supervisor, evidence::CONSOLE_FAULT, 1)?;
        let [saved_instruction, stack, _] =
            evidence::request(supervisor, evidence::CONSOLE_FAULT, 2)?;
        let flags = Flags::from_bits_truncate((header >> 8) as u8);
        Ok(Some(Self {
            instruction: flags.contains(Flags::INSTRUCTION_VALID).then_some(instruction),
            saved_instruction,
            stack,
            code: syndrome as u16,
        }))
    }

    fn draw(&self, screen: &mut Screen) -> Result<(), StatusCode> {
        screen.format(12, 53, Color::White, format_args!("FAULT CODE  {:04X}", self.code))?;
        if let Some(instruction) = self.instruction {
            screen.format(13, 53, Color::White, format_args!("INSTR {:016X}", instruction))?;
        } else {
            screen.line(13, 53, b"INSTR UNAVAILABLE", Color::White)?;
        }
        screen.format(
            14,
            53,
            Color::White,
            format_args!("PSW IP {:016X}", self.saved_instruction),
        )?;
        screen.format(15, 53, Color::White, format_args!("SP {:016X}", self.stack))
    }
}

pub struct Notice {
    text: &'static [u8],
    status: Option<StatusCode>,
}

impl Notice {
    pub const fn message(text: &'static [u8]) -> Self {
        Self { text, status: None }
    }

    pub fn result(
        result: Result<(), StatusCode>,
        success: &'static [u8],
        failure: &'static [u8],
    ) -> Self {
        match result {
            Ok(()) => Self::message(success),
            Err(status) => Self {
                text: failure,
                status: Some(status),
            },
        }
    }

    fn draw(&self, screen: &mut Screen) -> Result<(), StatusCode> {
        screen.line(20, 3, self.text, Color::Yellow)?;
        if let Some(status) = self.status {
            screen.format(
                20,
                62,
                Color::Red,
                format_args!("STATUS {:08X}", status.raw()),
            )?;
        }
        Ok(())
    }
}

pub struct View {
    pub page: Page,
    pub menu: Option<Menu>,
    pub notice: Notice,
    pub port_samples: Option<Samples>,
    devices: Devices,
    first_device: u64,
    generation: u64,
    previous: u64,
    previous_fault: Option<FaultSummary>,
}

impl View {
    pub fn open(supervisor: Handle) -> Result<Self, StatusCode> {
        let [generation, previous, _] = evidence::request(supervisor, evidence::CONSOLE, 0)?;
        let previous_fault = if previous == control::FAILED_SERVICE {
            FaultSummary::get(supervisor)?
        } else {
            None
        };
        Ok(Self {
            page: if generation == 1 {
                Page::Home
            } else {
                Page::Recovery
            },
            menu: None,
            notice: Notice::message(b""),
            port_samples: None,
            devices: Devices::get(supervisor)?,
            first_device: 0,
            generation,
            previous,
            previous_fault,
        })
    }

    pub fn scroll(&mut self, forward: bool) {
        if self.page != Page::Devices {
            self.notice = Notice::message(b"NEXT AND PREV PAGE THE DEVICE INVENTORY.");
        } else if forward {
            let next = self.first_device + DEVICES_PER_PAGE;
            if next < self.devices.count {
                self.first_device = next;
            }
        } else {
            self.first_device = self.first_device.saturating_sub(DEVICES_PER_PAGE);
        }
    }

    pub fn draw(&self, terminal: &Terminal, supervisor: Handle) -> Result<(), StatusCode> {
        let mut screen = Screen::new();
        screen.bar(
            1,
            1,
            78,
            b"  AFFINE / OPERATOR CONSOLE                                    Z/ARCH      ",
            Color::Cyan,
        )?;
        screen.line(
            4,
            2,
            b"----------------------------------------------------------------------------",
            Color::Blue,
        )?;
        screen.frame(5, 18, 2, 47, Color::Blue)?;
        screen.frame(5, 18, 51, 27, Color::Blue)?;
        self.status(&mut screen, supervisor)?;
        match self.page {
            Page::Home => home(&mut screen)?,
            Page::System => system::machine(&mut screen)?,
            Page::Devices => {
                system::inventory(&mut screen, supervisor, self.devices, self.first_device)?
            }
            Page::Version => system::version(&mut screen)?,
            Page::Capabilities => operations::capabilities(&mut screen, supervisor)?,
            Page::Storage => operations::storage(&mut screen, supervisor, self.devices.disk)?,
            Page::Recovery => operations::recovery(&mut screen, supervisor)?,
            Page::Performance => {
                operations::performance(&mut screen, supervisor, self.port_samples)?
            }
            Page::Help => help(&mut screen)?,
            Page::Color => colors(&mut screen)?,
        }
        menu::draw(&mut screen, self.page.menu(), self.menu)?;
        self.notice.draw(&mut screen)?;
        screen.line(21, 3, b"COMMAND >", Color::Cyan)?;
        screen.input_field(menu::COMMAND_ATTRIBUTE, menu::COMMAND_WIDTH)?;
        screen.line(
            21,
            57,
            if self.menu.is_some() {
                b"ITEM NUMBER + ENTER"
            } else {
                b"TYPE HELP FOR SYNTAX"
            },
            Color::Cyan,
        )?;
        screen.line(
            23,
            3,
            b"PF1 HOME   PF3 EXIT   PF9 DEVICES   PF10 MENU   PF11 NEXT MENU",
            Color::White,
        )?;
        present(terminal, &screen)
    }

    fn status(&self, screen: &mut Screen, supervisor: Handle) -> Result<(), StatusCode> {
        let [generation, reads, _] = evidence::request(supervisor, evidence::STORAGE, 0)?;
        screen.bar(6, 52, 25, b"  SESSION STATUS", Color::Cyan)?;
        screen.number(8, 53, "SERVICE GENERATION  ", self.generation)?;
        screen.number(9, 53, "DASD GENERATION     ", generation)?;
        screen.number(10, 53, "LABEL READS         ", reads)?;
        screen.format(
            11,
            53,
            Color::White,
            format_args!(
                "3270 {:04X} / DASD {:04X}",
                self.devices.console, self.devices.disk
            ),
        )?;
        let recovery = match self.previous {
            control::FIRST_START => b"RECOVERY  READY".as_slice(),
            control::IDLE_RESTART => b"RECOVERY  IDLE RESTART".as_slice(),
            control::FAILED_SERVICE => {
                if let Some(fault) = &self.previous_fault {
                    fault.draw(screen)?;
                }
                b"RECOVERY  SERVICE REPLACED".as_slice()
            }
            report => {
                let timing = control::RecoveryTiming::decode(report);
                screen.number(
                    12,
                    53,
                    "QUARANTINE AFTER MS ",
                    u64::from(timing.quarantine_ms),
                )?;
                screen.number(13, 53, "FENCE VERIFIED MS   ", u64::from(timing.fenced_ms))?;
                b"RECOVERY  OUTSTANDING I/O FENCED"
            }
        };
        screen.bar(19, 2, 76, recovery, Color::Green)
    }

    pub fn goodbye(terminal: &Terminal) -> Result<(), StatusCode> {
        let mut screen = Screen::new();
        screen.bar(1, 1, 78, b"  AFFINE / OPERATOR CONSOLE", Color::Cyan)?;
        screen.frame(6, 14, 14, 52, Color::Blue)?;
        screen.line(8, 18, b"SESSION ENDED", Color::Green)?;
        screen.line(10, 18, b"THE CONSOLE SERVICE HAS FINISHED.", Color::White)?;
        present(terminal, &screen)
    }
}

fn title(screen: &mut Screen, text: &[u8]) -> Result<(), StatusCode> {
    screen.bar(6, 4, 43, text, Color::Cyan)
}

fn home(screen: &mut Screen) -> Result<(), StatusCode> {
    title(screen, b"OPERATOR OVERVIEW")?;
    screen.line(
        8,
        5,
        b"3270  >  SUPERVISOR  >  DRIVER  >  DASD",
        Color::Cyan,
    )?;
    for (row, command, purpose) in [
        (
            10,
            b"READ LABEL".as_slice(),
            b"Read a real volume record".as_slice(),
        ),
        (
            11,
            b"TEST ACCESS".as_slice(),
            b"Show track access denied".as_slice(),
        ),
        (
            12,
            b"RUN BENCHMARK".as_slice(),
            b"Compare channel programs".as_slice(),
        ),
        (
            13,
            b"RESTART DRIVER".as_slice(),
            b"Replace the storage service".as_slice(),
        ),
    ] {
        screen.line(row, 5, command, Color::Green)?;
        screen.line(row, 21, purpose, Color::White)?;
    }
    screen.line(
        16,
        5,
        b"PF10 OPENS DROPDOWNS. VERSION SHOWS BUILD.",
        Color::White,
    )
}

fn help(screen: &mut Screen) -> Result<(), StatusCode> {
    title(screen, b"COMMAND REFERENCE")?;
    for (row, text) in [
        (8, b"MENU STORAGE / MENU RECOVERY".as_slice()),
        (9, b"SHOW SYSTEM / SHOW DEVICES".as_slice()),
        (10, b"SHOW CAPABILITIES / SHOW PERFORMANCE".as_slice()),
        (11, b"READ LABEL / TEST ACCESS".as_slice()),
        (12, b"RUN BENCHMARK / VERSION".as_slice()),
        (13, b"RESTART DRIVER / RESTART CONSOLE".as_slice()),
        (14, b"INJECT FAILURE / EXIT".as_slice()),
        (16, b"INVENTORY PAGES ACCEPT NEXT AND PREV.".as_slice()),
        (17, b"MENU ITEMS ACCEPT A NUMBER OR CURSOR.".as_slice()),
    ] {
        screen.line(row, 5, text, Color::White)?;
    }
    Ok(())
}

fn colors(screen: &mut Screen) -> Result<(), StatusCode> {
    title(screen, b"3270 COLOR DEMO")?;
    for (row, column, label, color) in [
        (9, 5, b" INFO".as_slice(), Color::Blue),
        (9, 26, b" ERROR".as_slice(), Color::Red),
        (11, 5, b" VERIFIED".as_slice(), Color::Green),
        (11, 26, b" ACTION".as_slice(), Color::Yellow),
    ] {
        screen.bar(row, column, 18, label, color)?;
    }
    Ok(())
}

fn present(terminal: &Terminal, screen: &Screen) -> Result<(), StatusCode> {
    match terminal.write(screen.bytes()) {
        Err(StatusCode::DEVICE_ERROR) => Ok(()), // Reconnect generates unsolicited Device End.
        result => result,
    }
}

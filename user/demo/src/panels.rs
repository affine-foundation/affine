// SPDX-License-Identifier: Apache-2.0

use crate::{
    control::{self, NULL, now},
    protocol::Screen,
    terminal::Terminal,
};
use affine_abi::{
    machine::{CpuSummary, ExecutionFlags, MachineInfo},
    status::StatusCode,
    syscall::{CPU_SUMMARY, MACHINE_INFO},
};
use affine_zx::syscall;

const CYAN: u8 = 0xF5;
const WHITE: u8 = 0xF7;
const GREEN: u8 = 0xF4;
const BLUE: u8 = 0xF1;
const YELLOW: u8 = 0xF6;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Home,
    System,
    Color,
}

impl Panel {
    pub fn next(self) -> Self {
        match self {
            Self::Home => Self::System,
            Self::System => Self::Color,
            Self::Color => Self::Home,
        }
    }

    fn draw(self, screen: &mut Screen) -> Result<(), StatusCode> {
        match self {
            Self::Home => {
                screen.line(7, 5, b"3270 TERMINAL DEMO", CYAN)?;
                screen.line(9, 5, b"CHANNEL-ATTACHED DISPLAY", WHITE)?;
                screen.line(10, 5, b"SUPERVISED USERSPACE SERVICE", WHITE)?;
                screen.line(13, 5, b"TYPE RESTART TO REPLACE THE SERVICE", WHITE)?;
                screen.line(14, 5, b"IN THIS TERMINAL SESSION.", WHITE)
            }
            Self::System => {
                let cpu = CpuSummary::from_words(syscall::call(CPU_SUMMARY, NULL, [0; 4])?)
                    .ok_or(StatusCode::INTERNAL_FAILURE)?;
                let machine = MachineInfo::from_words(syscall::call(MACHINE_INFO, NULL, [0; 4])?);
                screen.line(7, 5, b"SYSTEM INFORMATION", CYAN)?;
                screen.number(9, 5, b"CPUS ONLINE       ", u64::from(cpu.online))?;
                screen.number(10, 5, b"CPUS DISCOVERED   ", u64::from(cpu.discovered))?;
                screen.number(11, 5, b"IPL CPU           ", u64::from(cpu.bsp))?;
                screen.number(12, 5, b"BASE PAGE BYTES   ", machine.base_page_bytes)?;
                screen.number(13, 5, b"UPTIME SECONDS    ", now()? / 1_000_000_000)?;
                let iep = machine
                    .execution
                    .contains(ExecutionFlags::INSTRUCTION_EXECUTION_PROTECTION);
                screen.line(
                    14,
                    5,
                    if iep {
                        b"EXECUTE PROTECTION AVAILABLE"
                    } else {
                        b"EXECUTE PROTECTION UNAVAILABLE"
                    },
                    WHITE,
                )
            }
            Self::Color => {
                screen.line(7, 5, b"3270 COLOR DEMO", CYAN)?;
                screen.bar(9, 5, 18, b" BLUE", BLUE)?;
                screen.bar(9, 26, 18, b" RED", 0xF2)?;
                screen.bar(11, 5, 18, b" GREEN", GREEN)?;
                screen.bar(11, 26, 18, b" YELLOW", YELLOW)
            }
        }
    }
}

pub struct View {
    pub panel: Panel,
    pub notice: &'static [u8],
    generation: u64,
    previous: u64,
}

impl View {
    pub fn new(generation: u64, previous: u64) -> Self {
        Self {
            panel: if generation == 1 {
                Panel::Home
            } else {
                Panel::System
            },
            notice: b"",
            generation,
            previous,
        }
    }

    pub fn draw(&self, terminal: &Terminal) -> Result<(), StatusCode> {
        let mut screen = Screen::new();
        screen.bar(1, 2, 76, b"  AFFINE MICROKERNEL", CYAN)?;
        for (column, panel, label) in [
            (2, Panel::Home, b" PF1 HOME".as_slice()),
            (21, Panel::System, b" PF2 SYSTEM".as_slice()),
            (40, Panel::Color, b" PF4 COLORS".as_slice()),
        ] {
            if self.panel == panel {
                screen.bar(3, column, 17, label, CYAN)?;
            } else {
                screen.line(3, column, label, WHITE)?;
            }
        }
        screen.line(3, 68, b"PF3 EXIT", WHITE)?;

        screen.frame(5, 16, 2, 47, BLUE)?;
        screen.frame(5, 16, 51, 27, BLUE)?;
        self.panel.draw(&mut screen)?;
        screen.line(7, 53, b"CONSOLE SERVICE", CYAN)?;
        screen.number(9, 53, b"SERVICE GENERATION  ", self.generation)?;
        screen.line(10, 53, b"DEVICE  3270", WHITE)?;

        let recovery = match self.previous {
            control::FIRST_START => b"RECOVERY  READY".as_slice(),
            control::IDLE_RESTART => b"RECOVERY  IDLE RESTART".as_slice(),
            control::FAILED_SERVICE => b"RECOVERY  SERVICE REPLACED".as_slice(),
            report => {
                let timing = control::RecoveryTiming::decode(report);
                screen.number(
                    13,
                    53,
                    b"QUARANTINE AFTER MS ",
                    u64::from(timing.quarantine_ms),
                )?;
                screen.number(14, 53, b"FENCE VERIFIED MS   ", u64::from(timing.fenced_ms))?;
                b"RECOVERY  OUTSTANDING I/O FENCED"
            }
        };
        screen.bar(18, 2, 76, recovery, GREEN)?;
        if !self.notice.is_empty() {
            screen.line(19, 3, self.notice, YELLOW)?;
        }
        screen.line(21, 3, b"COMMAND", CYAN)?;
        screen.input_field(21, 13, 12)?;
        screen.line(
            21,
            29,
            b"ENTER NEXT   /   INFO   COLOR   RESTART   QUIT",
            WHITE,
        )?;
        present(terminal, &screen)
    }

    pub fn goodbye(terminal: &Terminal) -> Result<(), StatusCode> {
        let mut screen = Screen::new();
        screen.bar(1, 2, 76, b"  AFFINE MICROKERNEL", CYAN)?;
        screen.frame(6, 14, 14, 52, BLUE)?;
        screen.line(8, 18, b"SESSION ENDED", GREEN)?;
        screen.line(10, 18, b"THE CONSOLE SERVICE HAS FINISHED.", WHITE)?;
        screen.line(12, 18, b"DISCONNECT USING YOUR TERMINAL CLIENT.", WHITE)?;
        // Complete the final Erase/Write with keyboard restore before exit.
        present(terminal, &screen)
    }
}

fn present(terminal: &Terminal, screen: &Screen) -> Result<(), StatusCode> {
    match terminal.write(screen.bytes()) {
        Err(StatusCode::DEVICE_ERROR) => Ok(()), // Reconnect generates unsolicited Device End.
        result => result,
    }
}

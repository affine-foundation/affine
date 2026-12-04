// SPDX-License-Identifier: Apache-2.0

use crate::{
    operator::{Action, Page},
    protocol::{Color, Position, Screen},
};
use affine_abi::status::StatusCode;

pub const COMMAND_WIDTH: usize = 42;
pub const COMMAND_ATTRIBUTE: Position = Position::new(21, 12);
pub const COMMAND_START: Position = Position::new(21, 13);
const BAR_ROW: usize = 3;
const MENU_WIDTH: usize = 29;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Menu {
    System,
    Security,
    Storage,
    Recovery,
    Measure,
    Help,
}

const MENUS: [Menu; 6] = [
    Menu::System,
    Menu::Security,
    Menu::Storage,
    Menu::Recovery,
    Menu::Measure,
    Menu::Help,
];

impl Menu {
    fn label(self) -> &'static [u8] {
        match self {
            Self::System => b"SYSTEM",
            Self::Security => b"SECURITY",
            Self::Storage => b"STORAGE",
            Self::Recovery => b"RECOVERY",
            Self::Measure => b"MEASURE",
            Self::Help => b"HELP",
        }
    }

    fn column(self) -> usize {
        3 + self as usize * 12
    }

    fn left(self) -> usize {
        self.column().min(78 - MENU_WIDTH)
    }

    fn entries(self) -> &'static [(&'static [u8], Action)] {
        use Action::{Show, *};
        match self {
            Self::System => &[
                (b"Overview", Show(Page::Home)),
                (b"Machine information", Show(Page::System)),
                (b"Channel device inventory", Show(Page::Devices)),
            ],
            Self::Security => &[
                (b"Capability checks", Show(Page::Capabilities)),
                (b"Test out-of-scope read", TestAccess),
            ],
            Self::Storage => &[
                (b"Volume and driver", Show(Page::Storage)),
                (b"Read volume label", ReadLabel),
            ],
            Self::Recovery => &[
                (b"Recovery evidence", Show(Page::Recovery)),
                (b"Restart DASD driver", RestartDriver),
                (b"Inject in-flight failure", InjectFailure),
                (b"Restart console", RestartConsole),
            ],
            Self::Measure => &[
                (b"Latency results", Show(Page::Performance)),
                (b"Run benchmark", Benchmark),
            ],
            Self::Help => &[
                (b"Command reference", Show(Page::Help)),
                (b"Version and runtime", Show(Page::Version)),
                (b"Color support", Show(Page::Color)),
                (b"End session", Exit),
            ],
        }
    }

    pub fn next(self) -> Self {
        MENUS[(self as usize + 1) % MENUS.len()]
    }

    pub fn named(name: &[u8]) -> Option<Self> {
        MENUS.into_iter().find(|menu| menu.label() == name)
    }

    pub fn at(position: Position) -> Option<Self> {
        MENUS.into_iter().find(|menu| {
            position.row == BAR_ROW
                && (menu.column()..menu.column() + 11).contains(&position.column)
        })
    }

    pub fn item(self, index: usize) -> Option<Action> {
        self.entries().get(index).map(|(_, action)| *action)
    }

    pub fn at_item(self, position: Position) -> Option<Action> {
        if (self.left()..self.left() + MENU_WIDTH).contains(&position.column) {
            self.item(position.row.checked_sub(BAR_ROW + 2)?)
        } else {
            None
        }
    }
}

pub fn draw(screen: &mut Screen, current: Menu, selected: Option<Menu>) -> Result<(), StatusCode> {
    for group in MENUS {
        let column = group.column();
        if selected.unwrap_or(current) == group {
            screen.bar(BAR_ROW, column, 10, group.label(), Color::Cyan)?;
        } else {
            screen.line(BAR_ROW, column, group.label(), Color::White)?;
        }
    }
    if let Some(group) = selected {
        let left = group.left();
        screen.bar(BAR_ROW + 1, left, MENU_WIDTH, group.label(), Color::Cyan)?;
        for (index, (label, _)) in group.entries().iter().enumerate() {
            let row = BAR_ROW + 2 + index;
            screen.band(row, left, MENU_WIDTH, b"", Color::White)?;
            screen.format(row, left + 1, Color::Yellow, format_args!("{}", index + 1))?;
            screen.line(row, left + 4, label, Color::White)?;
        }
        screen.band(
            BAR_ROW + 2 + group.entries().len(),
            left,
            MENU_WIDTH,
            b" Select item and press Enter",
            Color::Cyan,
        )?;
    }
    Ok(())
}

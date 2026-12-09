// SPDX-License-Identifier: Apache-2.0

use crate::{
    menu::{self, Menu},
    protocol::{self, Position},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Home,
    System,
    Devices,
    Capabilities,
    Storage,
    Recovery,
    Performance,
    Version,
    Help,
    Color,
}

impl Page {
    pub fn menu(self) -> Menu {
        match self {
            Self::Home | Self::System | Self::Devices => Menu::System,
            Self::Capabilities => Menu::Security,
            Self::Storage => Menu::Storage,
            Self::Recovery => Menu::Recovery,
            Self::Performance => Menu::Measure,
            Self::Version | Self::Help | Self::Color => Menu::Help,
        }
    }
}

#[derive(Clone, Copy)]
pub enum Action {
    Show(Page),
    OpenMenu(Menu),
    CloseMenu,
    Refresh,
    Next,
    Previous,
    ReadLabel,
    TestAccess,
    Benchmark,
    RestartDriver,
    InjectFailure,
    RestartConsole,
    Exit,
    #[cfg(feature = "recovery-test")]
    ProbeConsole,
    #[cfg(feature = "recovery-test")]
    CrashConsole,
    InvalidCommand,
    UnassignedKey,
}

pub fn input(record: &[u8], page: Page, menu: Option<Menu>) -> Action {
    let Some((&aid, bytes)) = record.split_first() else {
        return Action::Refresh;
    };
    match aid {
        0xF1 => Action::Show(Page::Home),
        0xF2 => Action::Show(Page::System),
        0xF3 => Action::Exit,
        0xF4 => Action::Show(Page::Capabilities),
        0xF5 => Action::Show(Page::Storage),
        0xF6 => Action::Show(Page::Recovery),
        0xF7 => Action::Show(Page::Performance),
        0xF8 => Action::Show(Page::Color),
        0xF9 => Action::Show(Page::Devices),
        0x7A => match menu {
            Some(_) => Action::CloseMenu,
            None => Action::OpenMenu(page.menu()),
        },
        0x7B => Action::OpenMenu(menu.map_or(page.menu(), Menu::next)),
        0x6D => Action::CloseMenu, // CLEAR
        0x7D => enter(bytes, page, menu),
        _ => Action::UnassignedKey,
    }
}

fn enter(bytes: &[u8], page: Page, menu: Option<Menu>) -> Action {
    match bytes {
        [hi, lo] => select(Position::decode([*hi, *lo]), menu),
        [_, _, 0x11, hi, lo, field @ ..]
            if Position::decode([*hi, *lo]) == Some(menu::COMMAND_START) =>
        {
            let mut command = [0; menu::COMMAND_WIDTH];
            match protocol::decode_field(field, &mut command) {
                Some(b"") => Action::Refresh,
                Some(text) => parse(text, page, menu),
                None => Action::InvalidCommand,
            }
        }
        _ => Action::InvalidCommand,
    }
}

fn select(cursor: Option<Position>, menu: Option<Menu>) -> Action {
    if let Some(position) = cursor {
        if let Some(group) = Menu::at(position) {
            return Action::OpenMenu(group);
        }
        if let Some(action) = menu.and_then(|group| group.at_item(position)) {
            return action;
        }
    }
    Action::Refresh
}

fn parse(text: &[u8], page: Page, menu: Option<Menu>) -> Action {
    if let ([digit @ b'1'..=b'9'], Some(group)) = (text, menu) {
        return group
            .item(usize::from(*digit - b'1'))
            .unwrap_or(Action::InvalidCommand);
    }
    if let Some(name) = text.strip_prefix(b"MENU ") {
        return Menu::named(name).map_or(Action::InvalidCommand, Action::OpenMenu);
    }
    match text {
        b"MENU" => Action::OpenMenu(page.menu()),
        b"HELP" => Action::Show(Page::Help),
        b"VERSION" | b"ABOUT" => Action::Show(Page::Version),
        b"SHOW HOME" | b"HOME" => Action::Show(Page::Home),
        b"SHOW SYSTEM" | b"INFO" => Action::Show(Page::System),
        b"SHOW DEVICES" | b"DEVICES" => Action::Show(Page::Devices),
        b"SHOW CAPABILITIES" | b"CAPS" => Action::Show(Page::Capabilities),
        b"SHOW STORAGE" | b"DASD" => Action::Show(Page::Storage),
        b"SHOW RECOVERY" | b"RECOVERY" => Action::Show(Page::Recovery),
        b"SHOW PERFORMANCE" | b"PERF" => Action::Show(Page::Performance),
        b"SHOW COLORS" | b"COLOR" => Action::Show(Page::Color),
        b"READ LABEL" | b"READ" => Action::ReadLabel,
        b"TEST ACCESS" | b"DENY" => Action::TestAccess,
        b"RUN BENCHMARK" | b"BENCH" => Action::Benchmark,
        b"RESTART DRIVER" | b"FAILOVER" => Action::RestartDriver,
        b"INJECT FAILURE" | b"FAULT" => Action::InjectFailure,
        b"RESTART CONSOLE" | b"RESTART" => Action::RestartConsole,
        b"NEXT" => Action::Next,
        b"PREV" | b"PREVIOUS" => Action::Previous,
        b"REFRESH" => Action::Refresh,
        b"EXIT" | b"QUIT" => Action::Exit,
        #[cfg(feature = "recovery-test")]
        b"PROBE" => Action::ProbeConsole,
        #[cfg(feature = "recovery-test")]
        b"CRASH CONSOLE" => Action::CrashConsole,
        _ => Action::InvalidCommand,
    }
}

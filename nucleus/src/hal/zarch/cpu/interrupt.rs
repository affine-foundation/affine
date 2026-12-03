// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

mod context;
mod dispatch;
mod entry;
mod external;
mod io;
mod machine;
mod program;
mod svc;
mod wait;

pub(crate) use context::IrqContext;
pub(in crate::hal::zarch) use dispatch::{DispatchResult, RegistrationError, register};
pub(in crate::hal::zarch) use entry::hal_early_setup;
pub(super) use entry::{InterruptFrame, install};
pub(crate) use io::IoInterruption;
pub(crate) use machine::{channel_report_pending, channel_reports_drained, probe_channel_report};
pub(crate) use wait::{wait_for_external_call, wait_for_interrupt, wait_for_scheduler_interrupt};

#[cfg(feature = "ipl-tests")]
pub use program::{ipl_tests, ipl_user};
#[cfg(feature = "ipl-tests")]
pub use wait::wait_for_ipl_test;

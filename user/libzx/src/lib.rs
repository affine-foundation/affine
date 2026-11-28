#![no_std]

pub mod ipc;
pub mod syscall;
mod window;

pub use window::{LentWindow, Window, WindowError, WindowInfo};

pub mod art;
pub mod clock;
#[cfg(feature = "ipl-tests")]
pub(crate) mod cpacf;
pub(crate) mod crash;
pub mod ctlreg;
pub mod dat;
pub mod diag;
pub mod facility;
pub mod fixup;
pub(crate) mod interrupt;
pub mod inventory;
pub(crate) mod ipi;
pub mod irq;
mod lowcore;
pub(crate) mod program_call;
pub(crate) mod program_fault;
pub mod psw;
pub(crate) use lowcore::{crash_record_saved, save_crash_record};
pub mod percpu;
pub mod sclp;
pub mod sigp;
pub(crate) mod spin;
pub(in crate::hal::zarch) mod storage_key;
pub mod translate;
pub mod types;
pub mod uaccess;
pub(crate) mod user;

/// Perform z/Architecture serialization with BCR 15,0.
#[inline]
pub fn serialize_execution() {
    unsafe { core::arch::asm!("bcr 15,0", options(nostack, preserves_flags)) }
}

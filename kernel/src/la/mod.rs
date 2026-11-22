//! LoongArch platform handoff and self-check; disk and process policy live elsewhere.
pub mod mm;
pub mod pci;
pub mod trap;

pub fn init() {
    mm::enable();
}

#[cfg(all(feature = "la-platform", not(feature = "la-firstcase")))]
mod probe;
#[cfg(all(feature = "la-platform", not(feature = "la-firstcase")))]
pub use probe::verify;

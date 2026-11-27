//! LoongArch platform handoff and self-check; disk and process policy live elsewhere.
// The disk probe uses the device mappings and refill entry, with no user context.
#[cfg_attr(
    not(any(feature = "la-platform", feature = "la-firstcase")),
    allow(dead_code)
)]
pub mod mm;
#[cfg(feature = "net-platform")]
pub mod net;
pub mod pci;
#[cfg_attr(
    not(any(feature = "la-platform", feature = "la-firstcase")),
    allow(dead_code)
)]
pub mod timer;
#[cfg_attr(
    not(any(feature = "la-platform", feature = "la-firstcase")),
    allow(dead_code)
)]
pub mod trap;

pub fn init() {
    mm::enable();
}

#[cfg(all(feature = "la-platform", not(feature = "la-firstcase")))]
mod probe;
#[cfg(all(feature = "la-platform", not(feature = "la-firstcase")))]
pub use probe::verify;

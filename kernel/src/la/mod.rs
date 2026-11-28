//! LoongArch platform handoff and self-check; disk and process policy live elsewhere.
// The disk probe uses the device mappings and refill entry, with no user context.
#[cfg(any(feature = "la-disk", feature = "la-firstcase"))]
pub mod constant_clock;
#[cfg_attr(
    not(any(feature = "la-platform", feature = "la-firstcase")),
    allow(dead_code)
)]
pub mod mm;
pub mod pci;
#[cfg(feature = "la-suite")]
pub mod rtc;
pub mod timer;
#[cfg_attr(
    not(any(feature = "la-platform", feature = "la-firstcase")),
    allow(dead_code)
)]
pub mod trap;

pub fn init() {
    mm::enable();
    #[cfg(feature = "la-suite")]
    rtc::init();
}

#[cfg(all(feature = "la-platform", not(feature = "la-firstcase")))]
mod probe;
#[cfg(all(feature = "la-platform", not(feature = "la-firstcase")))]
pub use probe::verify;

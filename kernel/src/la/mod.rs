//! LoongArch platform handoff and self-check; disk and process policy live elsewhere.
// The disk probe uses the device mappings and refill entry, with no user context.
pub mod constant_clock;
#[cfg(any(feature = "la-entropy", feature = "la-suite"))]
#[cfg_attr(
    all(feature = "la-firstcase", not(feature = "la-suite")),
    allow(dead_code)
)]
pub mod entropy;
#[cfg_attr(
    not(any(feature = "la-platform", feature = "la-firstcase")),
    allow(dead_code)
)]
pub mod mm;
#[cfg(any(feature = "net-platform", feature = "la-suite"))]
pub mod net;
pub mod pci;
#[cfg(feature = "la-suite")]
pub mod rtc;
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
    #[cfg(feature = "la-suite")]
    rtc::init();
}

#[cfg(all(feature = "la-platform", not(feature = "la-firstcase")))]
mod probe;
#[cfg(all(feature = "la-platform", not(feature = "la-firstcase")))]
pub use probe::verify;

#[cfg(all(feature = "la-suite", feature = "la-nx-refill"))]
mod tlb;

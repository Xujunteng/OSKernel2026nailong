//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! Constants used in rCore for qemu

pub const MEMORY_END: usize = 0x8800_0000;

// Only register addresses go through this translation, never DMA.
#[cfg(any(
    feature = "rv-entropy",
    feature = "disk-readonly",
    feature = "net-platform"
))]
pub(crate) const fn register(physical: usize) -> usize {
    #[cfg(feature = "disk-suite")]
    return crate::mm::suite_root::DEVICE_BASE + physical;
    #[cfg(not(feature = "disk-suite"))]
    physical
}

// QEMU virt places the Goldfish RTC in the second page of the VIRT_TEST/RTC
// range mapped by the kernel below.
#[cfg(feature = "disk-suite")]
pub(crate) const GOLDFISH_RTC_BASE: usize = 0x0010_1000;

pub const MMIO: &[(usize, usize)] = &[
    (0x0010_0000, 0x00_2000), // VIRT_TEST/RTC in virt machine
    // Team C's discovery scans all eight legacy VirtIO MMIO windows. Kernel
    // page tables must map the whole interval before touching any of them.
    #[cfg(any(
        feature = "disk-readonly",
        feature = "net-platform",
        feature = "rv-entropy"
    ))]
    (0x1000_1000, 0x8000),
];

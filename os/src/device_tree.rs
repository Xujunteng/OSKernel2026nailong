//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! Device tree helpers.

use core::sync::atomic::{AtomicUsize, Ordering};
use fdt::Fdt;
use log::info;

static CLOCK_FREQ: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "disk-suite")]
use crate::sync::UPSafeCell;

// The QEMU virt bootloader supplies a fresh rng-seed before entering S-mode.
// Only kernel code can read this key. Use one counter for all disk processes.
#[cfg(feature = "disk-suite")]
static EXEC_KEY: UPSafeCell<Option<([u8; 32], u64)>> = unsafe { UPSafeCell::new(None) };

/// Initializes early device information from the flattened device tree.
pub(crate) fn init(dtb_pa: usize) {
    let fdt = unsafe { Fdt::from_ptr(dtb_pa as *const u32) }.expect("invalid device tree");
    #[cfg(feature = "disk-suite")]
    if let Some(seed) = fdt
        .find_node("/chosen")
        .and_then(|node| node.raw_property("rng-seed"))
        .map(|property| property.value)
        .filter(|seed| seed.len() >= 16 && seed.iter().any(|&byte| byte != 0))
    {
        *EXEC_KEY.exclusive_access() = Some((crate::sha256::digest(seed), 0));
    }
    let cpus = fdt.root().cpus();
    let clock_freq = cpus
        .common_timebase_frequency()
        .or_else(|| cpus.iter().next().map(|cpu| cpu.timebase_frequency()))
        .expect("missing timebase-frequency in device tree") as usize;
    CLOCK_FREQ.store(clock_freq, Ordering::Relaxed);
    info!("CLOCK_FREQ from device tree: {}", clock_freq);
}

/// Returns the number of `mtime` ticks per second.
pub(crate) fn clock_freq() -> usize {
    let clock_freq = CLOCK_FREQ.load(Ordering::Relaxed);
    assert!(clock_freq != 0, "device tree is not initialized");
    clock_freq
}

/// Derive the 16 bytes for one ELF image without exposing the boot seed.
#[cfg(feature = "disk-suite")]
pub(crate) fn exec_random() -> Option<[u8; 16]> {
    let mut state = EXEC_KEY.exclusive_access();
    let (key, counter) = state.as_mut()?;
    *counter = counter.checked_add(1)?;
    Some(crate::sha256::exec_random_block(key, *counter))
}

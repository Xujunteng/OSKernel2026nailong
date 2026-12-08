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

#[cfg(feature = "disk-suite")]
struct CpuInfo {
    hart: usize,
    isa: [u8; 256],
    compatible: [u8; 128],
}

#[cfg(feature = "disk-suite")]
static CPU_INFO: UPSafeCell<CpuInfo> = unsafe {
    UPSafeCell::new(CpuInfo {
        hart: 0,
        isa: [0; 256],
        compatible: [0; 128],
    })
};

/// Initializes early device information from the flattened device tree.
pub(crate) fn init(dtb_pa: usize, _hart_id: usize) {
    let fdt = unsafe { Fdt::from_ptr(dtb_pa as *const u32) }.expect("invalid device tree");
    #[cfg(feature = "disk-suite")]
    {
        let mut info = CPU_INFO.exclusive_access();
        info.hart = _hart_id;
        if let Some(cpu) = fdt.find_node("/cpus").and_then(|cpus| {
            cpus.children().into_iter().find(|cpu| {
                let name = cpu.name();
                name.name == "cpu"
                    && name
                        .unit_address
                        .and_then(|address| usize::from_str_radix(address, 16).ok())
                        == Some(_hart_id)
            })
        }) {
            fn copy_property(destination: &mut [u8], property: Option<&[u8]>) {
                if let Some(value) = property.and_then(|data| data.split(|&byte| byte == 0).next())
                    && value.len() <= destination.len()
                    && value.iter().all(|byte| byte.is_ascii_graphic())
                {
                    destination[..value.len()].copy_from_slice(value);
                }
            }
            copy_property(
                &mut info.isa,
                cpu.raw_property("riscv,isa").map(|p| p.value),
            );
            copy_property(
                &mut info.compatible,
                cpu.raw_property("compatible").map(|p| p.value),
            );
        }
    }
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

#[cfg(feature = "disk-suite")]
pub(crate) fn write_cpuinfo(out: &mut impl core::fmt::Write) -> core::fmt::Result {
    let info = CPU_INFO.exclusive_access();
    writeln!(
        out,
        "processor\t: 0\nhart\t\t: {}\narchitecture\t: riscv64",
        info.hart
    )?;
    for (name, bytes) in [
        ("isa", info.isa.as_slice()),
        ("uarch", info.compatible.as_slice()),
    ] {
        let text = core::str::from_utf8(bytes).unwrap().trim_end_matches('\0');
        if !text.is_empty() {
            writeln!(out, "{name}\t\t: {text}")?;
        }
    }
    writeln!(out, "timebase\t: {}\n", clock_freq())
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

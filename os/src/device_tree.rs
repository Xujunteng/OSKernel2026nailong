//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! Device tree helpers.

use core::sync::atomic::{AtomicUsize, Ordering};
use fdt::Fdt;
#[cfg(feature = "disk-suite")]
use fdt::parsing::{Panic, aligned::AlignedParser};
use log::info;

static CLOCK_FREQ: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "disk-suite")]
static RAM_END: AtomicUsize = AtomicUsize::new(0);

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
            if let Some(extensions) = cpu.raw_property("riscv,isa-extensions")
                && let Some(size) = cpu.raw_property("riscv,cboz-block-size")
            {
                crate::mm::block_zero::init(extensions.value, size.value);
            }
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
    #[cfg(feature = "disk-suite")]
    {
        let end = suite_ram_end(&fdt, dtb_pa);
        RAM_END.store(end, Ordering::Relaxed);
        println!("[boot] RV suite RAM end={:#x}", end);
    }
    let cpus = fdt.root().cpus();
    let clock_freq = cpus
        .common_timebase_frequency()
        .or_else(|| cpus.iter().next().map(|cpu| cpu.timebase_frequency()))
        .expect("missing timebase-frequency in device tree") as usize;
    CLOCK_FREQ.store(clock_freq, Ordering::Relaxed);
    info!("CLOCK_FREQ from device tree: {clock_freq}");
}

/// End of the physical page pool and its kernel identity mapping.
pub(crate) fn memory_end() -> usize {
    #[cfg(feature = "disk-suite")]
    {
        let end = RAM_END.load(Ordering::Relaxed);
        assert!(end != 0, "device tree is not initialized");
        end
    }
    #[cfg(not(feature = "disk-suite"))]
    crate::board::MEMORY_END
}

#[cfg(feature = "disk-suite")]
fn suite_ram_end<'a>(fdt: &Fdt<'a, (AlignedParser<'a>, Panic)>, dtb_pa: usize) -> usize {
    unsafe extern "C" {
        safe fn skernel();
        safe fn ekernel();
    }
    // Bound the identity map and frame metadata to the first 1 GiB of
    // QEMU virt RAM. The actual bank and any reservations can lower this end.
    const SUITE_RAM_CEILING: usize = 0xc000_0000;
    let image_start = linker_symbol_addr!(skernel);
    let image_end = linker_symbol_addr!(ekernel);
    let mut end = fdt
        .root()
        .memory()
        .reg()
        .iter::<usize, usize>()
        .find_map(|bank| {
            let bank = bank.expect("invalid QEMU RAM bank");
            let end = bank.address.checked_add(bank.len)?;
            (bank.address <= image_start && end >= image_end).then_some(end)
        })
        .expect("no QEMU RAM bank contains the RV kernel")
        .min(SUITE_RAM_CEILING);
    // 分配器只管理内核镜像之后的一段连续内存。遇到保留区就收紧上界，
    // 即使其后还有可用页，也不能让分配器跨过设备树或固件占用的区域。
    let mut reserve = |start: usize, size: usize| {
        if size != 0 && start.saturating_add(size) > image_end {
            end = end.min(start);
        }
    };
    reserve(dtb_pa, fdt.total_size());
    // SAFETY: the boot pointer and total size are those checked by Fdt::from_ptr.
    let bytes = unsafe { core::slice::from_raw_parts(dtb_pa as *const u8, fdt.total_size()) };
    let header = fdt.header();
    let entries = bytes
        .get(header.memory_reserve_map_offset as usize..header.structs_offset as usize)
        .expect("invalid FDT reservation map");
    let (entries, _) = entries.as_chunks::<16>();
    for entry in entries {
        let start = usize::from_be_bytes(entry[..8].try_into().unwrap());
        let size = usize::from_be_bytes(entry[8..].try_into().unwrap());
        if start == 0 && size == 0 {
            break;
        }
        reserve(start, size);
    }
    if let Some(node) = fdt.find_node("/reserved-memory") {
        for child in node.children().iter() {
            if let Some(reg) = child.reg() {
                for region in reg.iter::<usize, usize>() {
                    let region = region.expect("invalid reserved RV memory region");
                    reserve(region.address, region.len);
                }
            }
        }
    }
    let end = end & !(crate::config::PAGE_SIZE - 1);
    assert!(end > image_end, "no space for the RV physical page pool");
    end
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

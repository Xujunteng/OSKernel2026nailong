//! Root-bus PCI discovery and memory BAR allocation for the QEMU virt host.
use super::mm::{ECAM, PCI_MMIO, PCI_MMIO_END, device_address};
use core::ptr::{NonNull, addr_of_mut, read_volatile, write_volatile};

const BAR_COUNT: usize = 6;
const COMMAND: usize = 4;
const COMMAND_IO: u16 = 1;
const COMMAND_MEMORY: u16 = 2;
const COMMAND_MASTER: u16 = 4;

#[derive(Clone, Copy, Debug)]
pub struct Function {
    slot: u8,
    function: u8,
}

impl Function {
    #[cfg(all(feature = "la-platform", not(feature = "la-firstcase")))]
    pub fn bdf(self) -> (u8, u8) {
        (self.slot, self.function)
    }

    fn config(self, offset: usize, width: usize) -> NonNull<u8> {
        assert!(offset.is_multiple_of(width) && offset + width <= 4096);
        device_address(
            ECAM + (usize::from(self.slot) << 15) + (usize::from(self.function) << 12) + offset,
            width,
        )
        .unwrap()
    }

    pub fn read32(self, offset: usize) -> u32 {
        // SAFETY: config() bounds the aligned access to this ECAM function.
        unsafe { read_volatile(self.config(offset, 4).as_ptr().cast()) }
    }

    fn write32(self, offset: usize, value: u32) {
        // SAFETY: same address constraints as read32; used during PCI setup.
        unsafe { write_volatile(self.config(offset, 4).as_ptr().cast(), value) }
    }

    /// Write the command halfword, preserving the adjacent status register.
    ///
    /// # Safety
    /// Caller owns the device and must provision its DMA mappings and buffers
    /// before enabling bus mastering. Quiesce the device before disabling it
    /// or retain every outstanding DMA reservation if reset fails.
    pub unsafe fn write_command(self, command: u16) {
        // SAFETY: use the command halfword to avoid clearing status W1C bits.
        unsafe { write_volatile(self.config(COMMAND, 2).as_ptr().cast(), command) }
    }

    fn header(self) -> u8 {
        (self.read32(0x0c) >> 16) as u8
    }

    pub fn id(self) -> (u16, u16) {
        let id = self.read32(0);
        (id as u16, (id >> 16) as u16)
    }
}

pub fn root_devices() -> impl Iterator<Item = Function> {
    (0..32).flat_map(|slot| {
        let first = Function { slot, function: 0 };
        let count = if first.id().0 == 0xffff {
            0
        } else if first.header() & 0x80 != 0 {
            8
        } else {
            1
        };
        (0..count)
            .map(move |function| Function { slot, function })
            .filter(|device| device.id().0 != 0xffff)
    })
}

#[derive(Clone, Copy)]
pub struct Bar {
    pub base: usize,
    pub bytes: usize,
}

impl Bar {
    pub fn region(self, offset: usize, bytes: usize) -> Option<NonNull<u8>> {
        if offset.checked_add(bytes)? > self.bytes {
            return None;
        }
        device_address(self.base.checked_add(offset)?, bytes)
    }
}

struct Allocation {
    bytes_used: usize,
    bars: [[Option<Bar>; BAR_COUNT]; 32 * 8],
}

static mut ALLOCATION: Allocation = Allocation {
    bytes_used: 0,
    bars: [[None; BAR_COUNT]; 32 * 8],
};

pub struct Resources;

impl Resources {
    pub const fn new() -> Self {
        Self
    }

    /// Assign a type-0 endpoint's memory BARs or return its boot assignment.
    /// A new assignment leaves bus mastering off.
    ///
    /// # Safety
    /// Run on the boot hart with exclusive access to PCI provisioning.
    /// A yet-unassigned endpoint must be inactive, and no other allocator
    /// may rewrite bus addresses provisioned by this one.
    pub unsafe fn assign(
        &mut self,
        device: Function,
    ) -> Result<[Option<Bar>; BAR_COUNT], &'static str> {
        if device.header() & 0x7f != 0 {
            return Err("expected a type-0 PCI endpoint");
        }
        // SAFETY: all instances share this boot allocator. Caller serializes
        // BAR provisioning, so the borrow does not escape or overlap.
        let allocation = unsafe { &mut *addr_of_mut!(ALLOCATION) };
        let index = usize::from(device.slot) * 8 + usize::from(device.function);
        // 重复发现同一设备功能时沿用原有 BAR。重新分配会使驱动已保存的寄存器地址失效。
        let assigned = allocation.bars[index];
        if assigned.iter().any(Option::is_some) {
            return Ok(assigned);
        }
        let command = device.read32(COMMAND) as u16;
        let disabled = command & !(COMMAND_IO | COMMAND_MEMORY | COMMAND_MASTER);
        unsafe { device.write_command(disabled) };
        let result = Self::plan(device, PCI_MMIO + allocation.bytes_used);
        let (bars, next) = match result {
            Ok(plan) => plan,
            Err(error) => {
                unsafe { device.write_command(command) };
                return Err(error);
            }
        };
        for (index, bar) in bars.iter().enumerate() {
            if let Some(bar) = bar {
                let offset = 0x10 + 4 * index;
                let flags = device.read32(offset) & 0xf;
                device.write32(offset, bar.base as u32 | flags);
                if flags & 6 == 4 {
                    device.write32(offset + 4, (bar.base as u64 >> 32) as u32);
                }
            }
        }
        unsafe { device.write_command(disabled | COMMAND_MEMORY) };
        allocation.bytes_used = next - PCI_MMIO;
        allocation.bars[index] = bars;
        Ok(bars)
    }

    fn plan(
        device: Function,
        mut next: usize,
    ) -> Result<([Option<Bar>; BAR_COUNT], usize), &'static str> {
        let mut index = 0;
        let mut bars = [None; BAR_COUNT];
        while index < BAR_COUNT {
            let offset = 0x10 + 4 * index;
            let low = device.read32(offset);
            if low & 1 != 0 {
                index += 1; // I/O BARs remain disabled.
                continue;
            }
            let wide = low & 6 == 4;
            if (wide && index + 1 == BAR_COUNT) || (low & 6 != 0 && !wide) {
                return Err("unsupported PCI memory BAR type");
            }
            let high = if wide { device.read32(offset + 4) } else { 0 };
            device.write32(offset, u32::MAX);
            if wide {
                device.write32(offset + 4, u32::MAX);
            }
            let low_mask = device.read32(offset) & !0xf;
            let mask = if wide {
                (u64::from(device.read32(offset + 4)) << 32) | u64::from(low_mask)
            } else {
                u64::from(low_mask)
            };
            device.write32(offset, low);
            if wide {
                device.write32(offset + 4, high);
            }
            if mask != 0 {
                let size = if wide {
                    mask.wrapping_neg()
                } else {
                    u64::from(low_mask.wrapping_neg())
                } as usize;
                if !size.is_power_of_two() || size > PCI_MMIO_END - PCI_MMIO {
                    return Err("invalid or oversized PCI BAR");
                }
                let base = (next + (size - 1)) & !(size - 1);
                next = base + size;
                if next > PCI_MMIO_END {
                    return Err("PCI MMIO aperture exhausted");
                }
                bars[index] = Some(Bar { base, bytes: size });
            }
            index += if wide { 2 } else { 1 };
        }
        Ok((bars, next))
    }
}

/// Locate the virtio 1.2 common configuration without programming queues.
pub fn virtio_common(device: Function, bars: &[Option<Bar>; BAR_COUNT]) -> Option<NonNull<u8>> {
    let (bar, offset, bytes, _) = virtio_region(device, bars, 1, 16)?;
    if !offset.is_multiple_of(4) || bytes < 56 {
        return None;
    }
    bar.region(offset, bytes)
}

/// Locate the two-byte doorbell for a selected split queue.
#[cfg(any(feature = "la-entropy", feature = "la-suite"))]
pub(super) fn virtio_notify(
    device: Function,
    bars: &[Option<Bar>; BAR_COUNT],
    queue_offset: u16,
) -> Option<NonNull<u16>> {
    let (bar, offset, bytes, cap) = virtio_region(device, bars, 2, 20)?;
    let multiplier = device.read32(cap + 16) as usize;
    let doorbell = usize::from(queue_offset).checked_mul(multiplier)?;
    if doorbell.checked_add(2)? > bytes {
        return None;
    }
    let address = offset.checked_add(doorbell)?;
    if !address.is_multiple_of(2) {
        return None;
    }
    Some(bar.region(address, 2)?.cast())
}

fn virtio_region(
    device: Function,
    bars: &[Option<Bar>; BAR_COUNT],
    kind: u8,
    min_cap_bytes: usize,
) -> Option<(Bar, usize, usize, usize)> {
    if device.read32(COMMAND) & (1 << 20) == 0 {
        return None; // PCI Status.Capabilities List.
    }
    let mut cap = (device.read32(0x34) & 0xfc) as usize;
    for _ in 0..48 {
        if !(0x40..=0xfc).contains(&cap) {
            return None;
        }
        let header = device.read32(cap);
        if header as u8 == 9 && (header >> 24) as u8 == kind {
            let cap_bytes = ((header >> 16) as u8) as usize;
            if cap_bytes < min_cap_bytes || cap + cap_bytes > 256 {
                return None;
            }
            let index = device.read32(cap + 4) as u8 as usize;
            let offset = device.read32(cap + 8) as usize;
            let bytes = device.read32(cap + 12) as usize;
            let bar = bars.get(index).copied().flatten()?;
            bar.region(offset, bytes)?;
            return Some((bar, offset, bytes, cap));
        }
        cap = ((header >> 8) & 0xfc) as usize;
    }
    None
}

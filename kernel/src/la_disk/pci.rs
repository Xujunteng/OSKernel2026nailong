//! Modern VirtIO PCI register transport for QEMU's LoongArch virt root bus.
//! Uses the standard PCI_CFG access capability (VirtIO 1.2, section 4.1.4)
//! so direct-ELF boot does not need firmware-assigned BAR addresses.

use core::mem::size_of;
use core::ptr::{read_volatile, write_volatile};

const ECAM: usize = 0x2000_0000; // QEMU v8.2.2 include/hw/pci-host/ls7a.h
const VENDOR_CAP: u8 = 0x09;

#[derive(Clone, Copy)]
struct Region {
    bar: u8,
    offset: u32,
    length: u32,
}

pub(super) struct Pci {
    access: usize,
    common: Region,
    notify: Region,
    device: Region,
    multiplier: u32,
}

impl Pci {
    pub fn discover() -> Result<Self, &'static str> {
        // The boot machine connects the disk to bus 0, function 0.
        let cfg = (0..32)
            .map(|slot| ECAM + (slot << 15))
            .find(|cfg| {
                // SAFETY: each candidate is inside the QEMU PCI ECAM region.
                matches!(
                    unsafe { read_volatile(*cfg as *const u32) },
                    0x1042_1af4 | 0x1001_1af4
                )
            })
            .ok_or("no virtio-blk-pci on root bus")?;
        let mut common = None;
        let mut notify = None;
        let mut device = None;
        let mut access = None;
        let mut multiplier = 0;

        // SAFETY: accesses stay in this PCI function's first 256 ECAM bytes.
        unsafe {
            if read_volatile((cfg + 6) as *const u16) & 0x10 == 0 {
                return Err("PCI device has no capability list");
            }
            let mut offset = read_volatile((cfg + 0x34) as *const u8) as usize;
            let mut visited = 0u64;
            while offset != 0 {
                if !(0x40..=0xfc).contains(&offset)
                    || !offset.is_multiple_of(4)
                    || visited & (1 << (offset / 4)) != 0
                {
                    return Err("malformed PCI capabilities");
                }
                visited |= 1 << (offset / 4);
                let cap = cfg + offset;
                if read_volatile(cap as *const u8) == VENDOR_CAP {
                    let len = read_volatile((cap + 2) as *const u8) as usize;
                    if len < 16 || offset + len > 256 {
                        return Err("malformed virtio PCI capability");
                    }
                    let kind = read_volatile((cap + 3) as *const u8);
                    let bar = read_volatile((cap + 4) as *const u8);
                    if kind == 5 && len >= 20 {
                        access = Some(cap);
                    } else if bar < 6
                        && read_volatile((cfg + 0x10 + 4 * bar as usize) as *const u32) & 1 == 0
                    {
                        // Choose the MMIO notification capability when the device also offers PIO.
                        let region = Region {
                            bar,
                            offset: read_volatile((cap + 8) as *const u32),
                            length: read_volatile((cap + 12) as *const u32),
                        };
                        if !region.offset.is_multiple_of(4)
                            || region.offset.checked_add(region.length).is_none()
                        {
                            return Err("invalid virtio BAR region");
                        }
                        match kind {
                            1 if region.length >= 56 => common = Some(region),
                            2 if len >= 20 && region.length >= 2 => {
                                multiplier = read_volatile((cap + 16) as *const u32);
                                notify = Some(region);
                            }
                            4 if region.length >= 8 => device = Some(region),
                            _ => {}
                        }
                    }
                }
                offset = read_volatile((cap + 1) as *const u8) as usize;
            }
            let pci = Self {
                common: common.ok_or("missing common configuration")?,
                device: device.ok_or("missing block configuration")?,
                notify: notify.ok_or("missing queue notification")?,
                access: access.ok_or("no indirect PCI configuration access")?,
                multiplier,
            };
            // Enable bus mastering for DMA, disable INTx: this boot driver polls queue 0.
            let command = (cfg + 4) as *mut u16;
            write_volatile(command, read_volatile(command) | 0x404);
            Ok(pci)
        }
    }

    fn register<T>(&self, region: Region, offset: u32) -> *mut T {
        let width = size_of::<T>() as u32;
        // All callers request naturally aligned 1/2/4-byte VirtIO register accesses.
        assert!(
            offset.is_multiple_of(width)
                && width <= region.length
                && offset <= region.length - width
        );
        // SAFETY: access is a validated 20-byte PCI_CFG capability. A single
        // boot hart exclusively owns the indirect configuration window.
        unsafe {
            write_volatile((self.access + 4) as *mut u8, region.bar);
            write_volatile((self.access + 8) as *mut u32, region.offset + offset);
            write_volatile((self.access + 12) as *mut u32, width);
        }
        (self.access + 16) as *mut T
    }

    pub fn read<T: Copy>(&self, offset: u32) -> T {
        // SAFETY: callers use primitive integer types matching the common register.
        unsafe { read_volatile(self.register(self.common, offset)) }
    }

    pub fn write<T>(&self, offset: u32, value: T) {
        // SAFETY: same common configuration register contract as read().
        unsafe { write_volatile(self.register(self.common, offset), value) }
    }

    pub fn capacity(&self) -> Result<u64, &'static str> {
        for _ in 0..16 {
            let before: u8 = self.read(21);
            // SAFETY: discover() required an 8-byte block configuration region.
            let lo: u32 = unsafe { read_volatile(self.register(self.device, 0)) };
            let hi: u32 = unsafe { read_volatile(self.register(self.device, 4)) };
            if self.read::<u8>(21) == before {
                return Ok(u64::from(lo) | u64::from(hi) << 32);
            }
        }
        Err("unstable block capacity")
    }

    pub fn notify_offset(&self) -> Result<u32, &'static str> {
        let queue_offset = u32::from(self.read::<u16>(30));
        queue_offset
            .checked_mul(self.multiplier)
            .filter(|o| o.is_multiple_of(2) && *o <= self.notify.length - 2)
            .ok_or("invalid queue notification offset")
    }

    pub fn kick(&self, offset: u32) {
        // SAFETY: notify_offset() bounds and aligns this 16-bit register.
        unsafe {
            write_volatile(self.register(self.notify, offset), 0u16);
        }
    }
}

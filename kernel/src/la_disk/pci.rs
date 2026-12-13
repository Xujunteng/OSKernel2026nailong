//! Read-only block transport over the shared LoongArch PCI BAR mappings.
use crate::la::pci::{Resources, root_devices, virtio_common};
use core::mem::size_of;
use core::ptr::{NonNull, read_volatile, write_volatile};

pub(super) const DISK_ABSENT: &str = "no virtio-blk-pci on root bus";

#[derive(Clone, Copy)]
struct Region {
    base: NonNull<u8>,
    length: u32,
}

pub(super) struct Pci {
    common: Region,
    notify: Region,
    device: Region,
    multiplier: u32,
}

impl Pci {
    pub fn discover(index: usize) -> Result<Self, &'static str> {
        let device = root_devices()
            .filter(|device| matches!(device.id(), (0x1af4, 0x1042 | 0x1001)))
            .nth(index)
            .ok_or(DISK_ABSENT)?;
        // SAFETY: boot owns an inactive function and this is the sole BAR allocator.
        let bars = unsafe { Resources::new().assign(device)? };
        let common = virtio_common(device, &bars).ok_or("missing common configuration")?;
        let mut notify = None;
        let mut block = None;
        let mut multiplier = 0;
        let mut offset = (device.read32(0x34) & 0xff) as usize;
        let mut visited = 0u64;
        while offset != 0 {
            if !(0x40..=0xfc).contains(&offset)
                || !offset.is_multiple_of(4)
                || visited & (1 << (offset / 4)) != 0
            {
                return Err("malformed PCI capabilities");
            }
            visited |= 1 << (offset / 4);
            let header = device.read32(offset);
            if header as u8 == 9 {
                let len = ((header >> 16) & 0xff) as usize;
                if len < 16 || offset + len > 256 {
                    return Err("malformed virtio PCI capability");
                }
                let kind = (header >> 24) as u8;
                let bar = (device.read32(offset + 4) & 0xff) as usize;
                if matches!((kind, len), (2, 20..) | (4, 16..))
                    && let Some(window) = bars.get(bar).copied().flatten()
                {
                    let start = device.read32(offset + 8);
                    let length = device.read32(offset + 12);
                    if !start.is_multiple_of(4) || start.checked_add(length).is_none() {
                        return Err("invalid virtio BAR region");
                    }
                    if matches!((kind, len, length), (2, 20.., 2..) | (4, 16.., 8..)) {
                        let base = window
                            .region(start as usize, length as usize)
                            .ok_or("virtio region lies outside its BAR")?;
                        let region = Region { base, length };
                        if kind == 2 {
                            multiplier = device.read32(offset + 16);
                            notify = Some(region);
                        } else {
                            block = Some(region);
                        }
                    }
                }
            }
            offset = ((header >> 8) & 0xff) as usize;
        }
        let pci = Self {
            common: Region {
                base: common,
                length: 56,
            },
            device: block.ok_or("missing block configuration")?,
            notify: notify.ok_or("missing queue notification")?,
            multiplier,
        };
        // SAFETY: this is an inactive device with no configured queue. The
        // single disk driver programs its static DMA storage before DRIVER_OK.
        unsafe { device.write_command(device.read32(4) as u16 | 0x404) };
        Ok(pci)
    }

    fn register<T>(&self, region: Region, offset: u32) -> *mut T {
        let width = size_of::<T>() as u32;
        assert!(
            offset.is_multiple_of(width)
                && width <= region.length
                && offset <= region.length - width
        );
        region
            .base
            .as_ptr()
            .wrapping_add(offset as usize)
            .cast::<T>()
    }

    pub fn read<T: Copy>(&self, offset: u32) -> T {
        // SAFETY: callers use primitive integers matching the common configuration register.
        unsafe { read_volatile(self.register(self.common, offset)) }
    }

    pub fn write<T>(&self, offset: u32, value: T) {
        // SAFETY: same common configuration register contract as read().
        unsafe { write_volatile(self.register(self.common, offset), value) }
    }

    pub fn capacity(&self) -> Result<u64, &'static str> {
        for _ in 0..16 {
            let before: u8 = self.read(21);
            // SAFETY: discover() required an aligned 8-byte block configuration region.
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
        unsafe { write_volatile(self.register(self.notify, offset), 0u16) }
    }
}

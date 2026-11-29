//! SPDX-License-Identifier: GPL-3.0-only
//! Modern VirtIO PCI Ethernet adapter for the LoongArch QEMU virt board.

#[path = "../../../common/virtio_net.rs"]
mod driver;

use super::mm::dma_address;
use super::pci::{Bar, Function, Resources, root_devices, virtio_common};
use core::arch::asm;
use core::ptr::{NonNull, read_volatile, write_volatile};
use driver::{Addresses, QUEUE_SIZE, Transport};

#[derive(Clone, Copy)]
struct Region {
    base: NonNull<u8>,
    length: usize,
}

impl Region {
    fn register<T>(&self, offset: usize) -> Option<*mut T> {
        let address = self.base.as_ptr().wrapping_add(offset);
        if offset.checked_add(size_of::<T>())? > self.length
            || !address.addr().is_multiple_of(align_of::<T>())
        {
            return None;
        }
        Some(address.cast())
    }

    fn read<T: Copy>(&self, offset: usize) -> T {
        // SAFETY: the BAR contains the aligned register of the caller's width.
        unsafe { read_volatile(self.register(offset).expect("VirtIO register alignment")) }
    }

    fn write<T>(&self, offset: usize, value: T) {
        // SAFETY: the BAR contains the aligned register of the caller's width.
        unsafe {
            write_volatile(
                self.register(offset).expect("VirtIO register alignment"),
                value,
            )
        }
    }
}

pub(crate) struct Pci {
    function: Function,
    command: u16,
    common: Region,
    device: Region,
    notify: Region,
    multiplier: usize,
    notifications: [usize; 2],
}

impl Pci {
    fn open(function: Function, bars: &[Option<Bar>; 6]) -> Result<Self, &'static str> {
        let common = virtio_common(function, bars).ok_or("missing network common config")?;
        let common = Region {
            base: common,
            length: 56,
        };
        let mut notify = None;
        let mut device = None;
        let mut multiplier = 0;
        let mut offset = function.read32(0x34) as u8 as usize;
        let mut visited = 0u64;
        while offset != 0 {
            if !(0x40..=0xfc).contains(&offset)
                || !offset.is_multiple_of(4)
                || visited & (1 << (offset / 4)) != 0
            {
                return Err("invalid network PCI capability list");
            }
            visited |= 1 << (offset / 4);
            let header = function.read32(offset);
            let length = ((header >> 16) as u8) as usize;
            let kind = (header >> 24) as u8;
            if header as u8 == 9 && matches!(kind, 2 | 4) {
                let minimum = if kind == 2 { 20 } else { 16 };
                if length < minimum || offset + length > 256 {
                    return Err("invalid network PCI capability size");
                }
                let index = function.read32(offset + 4) as u8 as usize;
                let start = function.read32(offset + 8) as usize;
                let length = function.read32(offset + 12) as usize;
                let base = bars
                    .get(index)
                    .copied()
                    .flatten()
                    .and_then(|bar| bar.region(start, length))
                    .ok_or("network PCI capability outside its BAR")?;
                let region = Region { base, length };
                if kind == 2 {
                    if region.register::<u16>(0).is_none() {
                        return Err("unaligned network notification region");
                    }
                    multiplier = function.read32(offset + 16) as usize;
                    notify = Some(region);
                } else {
                    if length < 6 {
                        return Err("truncated network device region");
                    }
                    device = Some(region);
                }
            }
            offset = ((header >> 8) as u8) as usize;
        }
        let command = function.read32(4) as u16;
        Ok(Self {
            function,
            command,
            common,
            device: device.ok_or("missing network device config")?,
            notify: notify.ok_or("missing network notification config")?,
            multiplier,
            notifications: [0; 2],
        })
    }

    fn write_address(&self, register: usize, address: u64) {
        self.common.write(register, address as u32);
        self.common.write(register + 4, (address >> 32) as u32);
    }
}

impl Drop for Pci {
    fn drop(&mut self) {
        // SAFETY: driver::Device drops before its transport. Also stop bus
        // mastering when the device did not acknowledge a reset.
        unsafe { self.function.write_command(self.command & !4) };
    }
}

impl Transport for Pci {
    #[cfg(feature = "net-platform")]
    fn name(&self) -> &'static str {
        "pci"
    }

    fn modern(&self) -> bool {
        true
    }

    fn status(&self) -> u8 {
        self.common.read(20)
    }

    fn set_status(&self, value: u8) {
        if value & 4 != 0 {
            // SAFETY: both split queues and their static DMA buffers have
            // been configured. IRQs are disabled for the polled transport.
            unsafe { self.function.write_command(self.command | 0x404) };
        }
        self.common.write(20, value);
        self.barrier();
    }

    fn features(&self, page: u32) -> u32 {
        self.common.write(0, page);
        self.common.read(4)
    }

    fn set_features(&self, page: u32, bits: u32) {
        self.common.write(8, page);
        self.common.write(12, bits);
    }

    fn mac_address(&self) -> Result<[u8; 6], &'static str> {
        for _ in 0..16 {
            let generation: u8 = self.common.read(21);
            let mac = core::array::from_fn(|index| self.device.read(index));
            if self.common.read::<u8>(21) == generation {
                return Ok(mac);
            }
        }
        Err("network MAC configuration changed during read")
    }

    fn setup_queue(&mut self, queue: u16, addresses: Addresses) -> Result<(), &'static str> {
        self.common.write(22, queue);
        if self.common.read::<u16>(24) < QUEUE_SIZE || self.common.read::<u16>(28) != 0 {
            return Err("network PCI queue unavailable");
        }
        let notify = usize::from(self.common.read::<u16>(30))
            .checked_mul(self.multiplier)
            .filter(|&offset| self.notify.register::<u16>(offset).is_some())
            .ok_or("invalid network notification offset")?;
        self.notifications[usize::from(queue)] = notify;
        self.common.write(24, QUEUE_SIZE);
        self.write_address(32, addresses.desc);
        self.write_address(40, addresses.avail);
        self.write_address(48, addresses.used);
        self.barrier();
        self.common.write(28, 1u16);
        Ok(())
    }

    fn notify(&self, queue: u16) {
        self.notify
            .write(self.notifications[usize::from(queue)], queue);
    }

    fn acknowledge(&self) {
        // The PCI command disables INTx and no MSI-X vectors are configured.
    }

    fn dma_address(&self, ptr: *const u8, len: usize) -> Option<u64> {
        dma_address(NonNull::new(ptr.cast_mut())?, len)
    }

    fn barrier(&self) {
        // SAFETY: orders CPU and compiler accesses to the device and DMA rings.
        unsafe { asm!("dbar 0", options(nostack)) };
    }

    fn ticks(&self) -> u64 {
        super::timer::ticks()
    }

    fn frequency(&self) -> Option<u64> {
        super::timer::frequency()
    }
}

/// An exclusive, polled network link for the LA boot hart.
pub(crate) type Link = driver::Device<Pci>;

/// Open the mapped VirtIO NIC for use with the shared Ethernet adapter.
///
/// # Safety
/// Enable platform mappings first and serialize all PCI provisioning and NIC
/// hardware access on the boot hart. Do not reopen while the handle is live.
pub(crate) unsafe fn open() -> Result<Option<Link>, &'static str> {
    let Some(function) =
        root_devices().find(|device| matches!(device.id(), (0x1af4, 0x1041 | 0x1000)))
    else {
        return Ok(None);
    };
    // SAFETY: boot-hart provisioning and ownership are caller requirements.
    let bars = unsafe { Resources::new().assign(function) }?;
    driver::Device::open(Pci::open(function, &bars)?).map(Some)
}

#[cfg(feature = "net-platform")]
pub(crate) fn probe() {
    // SAFETY: the boot hart owns the initialized address map and NIC.
    if let Some(device) = unsafe { open() }.expect("VirtIO network initialization") {
        driver::probe(device).expect("VirtIO network probe");
    } else {
        crate::println!("[net-platform] no-device");
    }
}

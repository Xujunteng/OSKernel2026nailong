//! SPDX-License-Identifier: GPL-3.0-only
//! RISC-V VirtIO network registers in QEMU virt's MMIO range.

#[path = "../../common/virtio_net.rs"]
mod driver;

use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};
use driver::{Addresses, QUEUE_SIZE, Transport};

pub(crate) struct Mmio {
    base: usize,
    version: u32,
}

impl Mmio {
    fn get(&self, offset: usize) -> u32 {
        // SAFETY: discovery confines base to the board's VirtIO window and
        // callers use naturally aligned 32-bit MMIO registers.
        unsafe { read_volatile((self.base + offset) as *const u32) }
    }

    fn put(&self, offset: usize, value: u32) {
        // SAFETY: same MMIO range and width as get().
        unsafe { write_volatile((self.base + offset) as *mut u32, value) }
    }

    fn discover() -> Option<Self> {
        (1..=8)
            .map(|slot| Self {
                base: crate::board::register(0x1000_0000 + slot * 0x1000),
                version: 0,
            })
            .find(|candidate| candidate.get(0) == 0x7472_6976 && candidate.get(8) == 1)
            .map(|mut device| {
                device.version = device.get(4);
                device
            })
    }

    fn write_address(&self, register: usize, address: u64) {
        self.put(register, address as u32);
        self.put(register + 4, (address >> 32) as u32);
    }
}

impl Transport for Mmio {
    #[cfg(feature = "net-platform")]
    fn name(&self) -> &'static str {
        if self.modern() { "mmio-v2" } else { "mmio-v1" }
    }

    fn modern(&self) -> bool {
        self.version == 2
    }

    fn status(&self) -> u8 {
        self.get(0x70) as u8
    }

    fn set_status(&self, value: u8) {
        self.put(0x70, u32::from(value));
        self.barrier();
    }

    fn features(&self, page: u32) -> u32 {
        self.put(0x14, page);
        self.get(0x10)
    }

    fn set_features(&self, page: u32, bits: u32) {
        self.put(0x24, page);
        self.put(0x20, bits);
    }

    fn mac_address(&self) -> Result<[u8; 6], &'static str> {
        for _ in 0..16 {
            let generation = if self.modern() {
                Some(self.get(0xfc))
            } else {
                None
            };
            let mac = core::array::from_fn(|index| {
                // SAFETY: the VirtIO net configuration begins with 6 MAC bytes.
                unsafe { read_volatile((self.base + 0x100 + index) as *const u8) }
            });
            if generation.is_none_or(|before| before == self.get(0xfc)) {
                return Ok(mac);
            }
        }
        Err("network MAC configuration changed during read")
    }

    fn setup_queue(&mut self, queue: u16, addresses: Addresses) -> Result<(), &'static str> {
        self.put(0x30, u32::from(queue));
        let maximum = self.get(0x34);
        let ready = self.get(if self.modern() { 0x44 } else { 0x40 });
        if maximum < u32::from(QUEUE_SIZE) || ready != 0 {
            return Err("network MMIO queue unavailable");
        }
        self.put(0x38, u32::from(QUEUE_SIZE));
        if self.modern() {
            self.write_address(0x80, addresses.desc);
            self.write_address(0x90, addresses.avail);
            self.write_address(0xa0, addresses.used);
            self.barrier();
            self.put(0x44, 1);
        } else {
            if !addresses.desc.is_multiple_of(4096)
                || addresses.desc + 4096 != addresses.used
                || addresses.desc + 16 * u64::from(QUEUE_SIZE) != addresses.avail
            {
                return Err("network legacy queue layout mismatch");
            }
            self.put(0x28, 4096);
            self.put(0x3c, 4096);
            self.barrier();
            self.put(0x40, (addresses.desc >> 12) as u32);
        }
        Ok(())
    }

    fn notify(&self, queue: u16) {
        self.put(0x50, u32::from(queue));
    }

    fn acknowledge(&self) {
        self.put(0x64, self.get(0x60));
    }

    fn dma_address(&self, ptr: *const u8, len: usize) -> Option<u64> {
        let start = ptr.addr();
        let end = start.checked_add(len)?;
        (start >= 0x8020_0000 && end <= crate::board::MEMORY_END).then_some(start as u64)
    }

    fn barrier(&self) {
        // SAFETY: fence orders normal DMA accesses and device MMIO.
        unsafe { asm!("fence iorw, iorw", options(nostack)) }
    }

    fn ticks(&self) -> u64 {
        crate::timer::get_time() as u64
    }

    fn frequency(&self) -> Option<u64> {
        Some(crate::device_tree::clock_freq() as u64)
    }
}

/// An exclusive, polled network link for the RV boot hart.
pub(crate) type Link = driver::Device<Mmio>;

/// Open the mapped VirtIO NIC for use with the shared Ethernet adapter.
///
/// # Safety
/// Initialize the board address map first and serialize all hardware access on
/// the boot hart. Keep this handle exclusive until it has been dropped.
pub(crate) unsafe fn open() -> Result<Option<Link>, &'static str> {
    let Some(device) = Mmio::discover() else {
        return Ok(None);
    };
    if !matches!(device.version, 1 | 2) {
        return Err("unsupported VirtIO MMIO network version");
    }
    driver::Device::open(device).map(Some)
}

#[cfg(feature = "net-platform")]
pub(super) fn probe() {
    // SAFETY: the boot hart owns the initialized address map and NIC.
    if let Some(device) = unsafe { open() }.expect("VirtIO network initialization") {
        driver::probe(device).expect("VirtIO network probe");
    } else {
        crate::println!("[net-platform] no-device");
    }
}

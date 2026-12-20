//! SPDX-License-Identifier: GPL-3.0-only
//! Boot-hart VirtIO entropy source for QEMU virt's RV MMIO transports.

use crate::timer::{frequency, get_time};
use core::arch::asm;
use core::ptr::{addr_of_mut, read_volatile, write_volatile};

const CHUNK_BYTES: usize = 256;
const PAGE_BYTES: usize = 4096;
const VERSION_1: u32 = 1; // Feature bit 32 on page 1.
const FEATURES_OK: u32 = 8;
const DRIVER_OK: u32 = 4;
const DEVICE_NEEDS_RESET: u32 = 64;
const FAILED: u32 = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Unavailable,
    Setup,
    TimedOut,
    InvalidCompletion,
}

#[repr(C, align(4096))]
struct Queue {
    descriptor: Descriptor,
    available: Available,
    pad: [u8; PAGE_BYTES - size_of::<Descriptor>() - size_of::<Available>()],
    used: Used,
    bytes: [u8; CHUNK_BYTES],
}

#[repr(C)]
struct Descriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

#[repr(C)]
struct Available {
    flags: u16,
    index: u16,
    head: u16,
    used_event: u16,
}

#[repr(C)]
struct Used {
    flags: u16,
    index: u16,
    id: u32,
    length: u32,
    available_event: u16,
}

const _: () = assert!(
    core::mem::offset_of!(Queue, available) == 16
        && core::mem::offset_of!(Queue, used) == PAGE_BYTES
);

// Dedicated DMA memory. It remains reserved even if a faulty device cannot reset.
// The entry point clears BSS, so queue flags are set explicitly at setup.
static mut QUEUE: Queue = Queue {
    descriptor: Descriptor {
        address: 0,
        length: 0,
        flags: 0,
        next: 0,
    },
    available: Available {
        flags: 0,
        index: 0,
        head: 0,
        used_event: 0,
    },
    pad: [0; PAGE_BYTES - size_of::<Descriptor>() - size_of::<Available>()],
    used: Used {
        flags: 0,
        index: 0,
        id: 0,
        length: 0,
        available_event: 0,
    },
    bytes: [0; CHUNK_BYTES],
};

struct Device {
    base: usize,
    modern: bool,
    sequence: u16,
    timeout_ticks: usize,
}

enum State {
    Uninitialized,
    Ready(Device),
    Failed(Error),
}

static mut STATE: State = State::Uninitialized;

fn barrier() {
    // SAFETY: order both MMIO and DMA, including compiler accesses.
    unsafe { asm!("fence iorw, iorw", options(nostack)) };
}

impl Device {
    fn read(&self, register: usize) -> u32 {
        // SAFETY: discovery is confined to the mapped RV virt MMIO aperture.
        // All register accesses are naturally aligned 32-bit words.
        unsafe { read_volatile((self.base + register) as *const u32) }
    }

    fn write(&self, register: usize, value: u32) {
        // SAFETY: same MMIO address contract as read().
        unsafe { write_volatile((self.base + register) as *mut u32, value) };
        barrier();
    }

    fn address(&self, register: usize, address: usize) {
        self.write(register, address as u32);
        self.write(register + 4, (address >> 32) as u32);
    }

    fn open() -> Result<Self, Error> {
        let mut device = (1..=8)
            .map(|slot| Self {
                base: crate::board::register(0x1000_0000 + slot * PAGE_BYTES),
                modern: false,
                sequence: 0,
                timeout_ticks: (frequency() / 4).max(1),
            })
            .find(|device| device.read(0) == 0x7472_6976 && device.read(8) == 4)
            .ok_or(Error::Unavailable)?;
        device.modern = match device.read(4) {
            1 => false,
            2 => true,
            _ => return Err(Error::Setup),
        };
        // Decline an endpoint that has already been claimed.
        if device.read(0x70) != 0 || !device.reset() {
            return Err(Error::Setup);
        }
        if let Err(error) = device.configure() {
            device.write(0x70, device.read(0x70) | FAILED);
            return Err(error);
        }
        Ok(device)
    }

    fn configure(&self) -> Result<(), Error> {
        self.write(0x70, 1); // ACKNOWLEDGE
        self.write(0x70, 3); // ACKNOWLEDGE | DRIVER
        self.write(0x24, 0);
        self.write(0x20, 0); // The entropy device defines no device-specific features.
        let mut status = 3;
        if self.modern {
            self.write(0x14, 1);
            if self.read(0x10) & VERSION_1 == 0 {
                return Err(Error::Setup);
            }
            self.write(0x24, 1);
            self.write(0x20, VERSION_1);
            status |= FEATURES_OK;
            self.write(0x70, status);
            if self.read(0x70) & FEATURES_OK == 0 {
                return Err(Error::Setup);
            }
        }
        self.write(0x30, 0);
        if self.read(0x34) == 0 || self.read(if self.modern { 0x44 } else { 0x40 }) != 0 {
            return Err(Error::Setup);
        }
        let queue = addr_of_mut!(QUEUE);
        let dma = queue.addr();
        if dma < 0x8020_0000
            || dma
                .checked_add(size_of::<Queue>())
                .is_none_or(|end| end > crate::board::MEMORY_END)
        {
            return Err(Error::Setup);
        }
        // SAFETY: RV maps the static queue at the same physical address. No
        // device owns the queue until its addresses are published below.
        let (available, used) = unsafe {
            write_volatile(
                addr_of_mut!((*queue).descriptor.address),
                addr_of_mut!((*queue).bytes).addr() as u64,
            );
            write_volatile(addr_of_mut!((*queue).descriptor.flags), 2); // device-writable
            write_volatile(addr_of_mut!((*queue).available.flags), 1); // poll completion
            (
                addr_of_mut!((*queue).available).addr(),
                addr_of_mut!((*queue).used).addr(),
            )
        };
        self.write(0x38, 1);
        if self.modern {
            self.address(0x80, dma);
            self.address(0x90, available);
            self.address(0xa0, used);
            self.write(0x44, 1);
        } else {
            let pfn = u32::try_from(dma / PAGE_BYTES).map_err(|_| Error::Setup)?;
            self.write(0x28, PAGE_BYTES as u32);
            self.write(0x3c, PAGE_BYTES as u32);
            self.write(0x40, pfn);
        }
        self.write(0x70, status | DRIVER_OK);
        Ok(())
    }

    fn request(&mut self, output: &mut [u8]) -> Result<usize, Error> {
        let requested = output.len().min(CHUNK_BYTES);
        let queue = addr_of_mut!(QUEUE);
        let next = self.sequence.wrapping_add(1);
        // SAFETY: this is the only in-flight request. Publish the descriptor
        // before its available index, then ring the MMIO doorbell.
        unsafe {
            write_volatile(addr_of_mut!((*queue).descriptor.length), requested as u32);
            barrier();
            write_volatile(addr_of_mut!((*queue).available.index), next);
        }
        barrier();
        self.write(0x50, 0);
        let start = get_time();
        loop {
            if self.read(0x70) & DEVICE_NEEDS_RESET != 0 {
                return Err(Error::InvalidCompletion);
            }
            barrier();
            // SAFETY: used-index is shared with the device and read volatile.
            let used = unsafe { read_volatile(addr_of_mut!((*queue).used.index)) };
            if used != self.sequence {
                barrier();
                // SAFETY: the used index was observed after the DMA barrier.
                let (id, written) = unsafe {
                    (
                        read_volatile(addr_of_mut!((*queue).used.id)),
                        read_volatile(addr_of_mut!((*queue).used.length)) as usize,
                    )
                };
                if used != next || id != 0 || written == 0 || written > requested {
                    return Err(Error::InvalidCompletion);
                }
                for (index, byte) in output[..written].iter_mut().enumerate() {
                    // SAFETY: copy only the completed prefix of the fixed DMA buffer.
                    *byte = unsafe {
                        read_volatile(addr_of_mut!((*queue).bytes).cast::<u8>().add(index))
                    };
                }
                self.sequence = next;
                self.write(0x64, self.read(0x60) & 1); // Used-buffer interrupt only.
                return Ok(written);
            }
            if get_time().wrapping_sub(start) >= self.timeout_ticks {
                return Err(Error::TimedOut);
            }
            core::hint::spin_loop();
        }
    }

    fn reset(&self) -> bool {
        self.write(0x70, 0);
        let start = get_time();
        while self.read(0x70) != 0 {
            if get_time().wrapping_sub(start) >= self.timeout_ticks {
                return false;
            }
            core::hint::spin_loop();
        }
        true
    }
}

/// Read up to 256 hardware bytes into a kernel buffer, preserving any suffix.
/// An empty request returns zero. Device errors leave the buffer unchanged.
///
/// # Safety
/// Call after RV address-map and timer initialization on the boot hart with
/// kernel interrupts masked. Calls must not overlap or reenter.
pub(crate) unsafe fn fill(output: &mut [u8]) -> Result<usize, Error> {
    if output.is_empty() {
        return Ok(0);
    }
    // SAFETY: the caller serializes this state and the fixed DMA queue.
    let state = unsafe { &mut *addr_of_mut!(STATE) };
    if matches!(state, State::Uninitialized) {
        *state = match Device::open() {
            Ok(device) => State::Ready(device),
            Err(error) => State::Failed(error),
        };
    }
    match state {
        State::Ready(device) => match device.request(output) {
            Ok(bytes) => Ok(bytes),
            Err(error) => {
                device.reset();
                // Never reuse this DMA area, including if reset timed out.
                *state = State::Failed(error);
                Err(error)
            }
        },
        State::Failed(error) => Err(*error),
        State::Uninitialized => unreachable!(),
    }
}

#[cfg(not(feature = "disk-suite"))]
pub(super) fn verify() {
    let mut first = [0x55; CHUNK_BYTES + 1];
    let mut second = [0xaa; CHUNK_BYTES + 1];
    // SAFETY: the probe is the only user of this driver on the boot hart.
    unsafe {
        assert_eq!(fill(&mut []), Ok(0));
        match fill(&mut first) {
            Err(Error::Unavailable) => {
                println!("[rv-entropy] unavailable");
            }
            Err(error) => panic!("entropy initialization or first request: {error:?}"),
            Ok(count) => {
                assert!(first[..count].iter().any(|&byte| byte != 0x55));
                assert!(first[count..].iter().all(|&byte| byte == 0x55));
                match fill(&mut second) {
                    Ok(other) => {
                        assert!(second[..other].iter().any(|&byte| byte != 0xaa));
                        assert!(second[other..].iter().all(|&byte| byte == 0xaa));
                        assert_ne!(first[..count], second[..other]);
                        println!("[rv-entropy] verified bytes={} requests=2", count + other);
                    }
                    Err(Error::TimedOut) if count < CHUNK_BYTES => {
                        assert_eq!(second, [0xaa; CHUNK_BYTES + 1]);
                        assert_eq!(fill(&mut second), Err(Error::TimedOut));
                        println!("[rv-entropy] short-read bytes={}", count);
                        println!("[rv-entropy] timeout quarantined");
                    }
                    Err(error) => panic!("entropy second request: {error:?}"),
                }
            }
        }
    }
}

//! SPDX-License-Identifier: GPL-3.0-only
//! Boot-hart entropy for LoongArch VirtIO and userspace exec.

use super::constant_clock::{frequency, ticks};
use super::mm::dma_address;
use super::pci::{Bar, Function, Resources, root_devices, virtio_common, virtio_notify};
use core::arch::asm;
use core::ptr::{NonNull, addr_of_mut, read_volatile, write_volatile};

const CHUNK_BYTES: usize = 256;
const VERSION_1: u32 = 1; // Feature bit 32, in feature page 1.
const DRIVER_OK: u8 = 4;
const FEATURES_OK: u8 = 8;
const DEVICE_NEEDS_RESET: u8 = 64;
const FAILED: u8 = 128;
const INTX_DISABLE: u16 = 1 << 10;
const BUS_MASTER: u16 = 1 << 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Unavailable,
    Setup,
    TimedOut,
    InvalidCompletion,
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

#[repr(C, align(16))]
struct Queue {
    descriptor: Descriptor,
    available: Available,
    used: Used,
    bytes: [u8; CHUNK_BYTES],
}

static mut QUEUE: Queue = Queue {
    descriptor: Descriptor {
        address: 0,
        length: 0,
        flags: 2,
        next: 0,
    },
    available: Available {
        flags: 1,
        index: 0,
        head: 0,
        used_event: 0,
    },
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
    pci: Function,
    command: u16,
    common: NonNull<u8>,
    notify: NonNull<u16>,
    sequence: u16,
    timeout_ticks: u64,
}

enum State {
    Uninitialized,
    Ready(Device),
    Failed(Error),
}

static mut STATE: State = State::Uninitialized;

fn barrier() {
    // SAFETY: order CPU and compiler accesses to the device and DMA area.
    unsafe { asm!("dbar 0", options(nostack)) };
}

fn dma<T>(ptr: *mut T) -> Result<u64, Error> {
    dma_address(
        NonNull::new(ptr.cast()).ok_or(Error::Setup)?,
        size_of::<T>(),
    )
    .ok_or(Error::Setup)
}

impl Device {
    // The common capability was validated by pci::virtio_common. All call
    // sites use aligned fields within the checked 56-byte common region.
    fn read<T: Copy>(&self, offset: usize) -> T {
        unsafe { read_volatile(self.common.as_ptr().wrapping_add(offset).cast()) }
    }

    fn write<T>(&self, offset: usize, value: T) {
        unsafe { write_volatile(self.common.as_ptr().wrapping_add(offset).cast(), value) };
        barrier();
    }

    fn open() -> Result<Self, Error> {
        let pci = root_devices()
            .find(|f| matches!(f.id(), (0x1af4, 0x1044 | 0x1005)))
            .ok_or(Error::Unavailable)?;
        let timeout_ticks = (frequency().ok_or(Error::Setup)? / 4).max(1);
        if pci.read32(4) as u16 & BUS_MASTER != 0 {
            return Err(Error::Setup);
        }
        // SAFETY: fill() serializes boot-hart PCI setup for this endpoint.
        let bars = unsafe { Resources::new().assign(pci) }.map_err(|_| Error::Setup)?;
        let common = virtio_common(pci, &bars).ok_or(Error::Setup)?;
        let command = (pci.read32(4) as u16 | INTX_DISABLE) & !BUS_MASTER;
        // SAFETY: if this device is already running, decline without taking
        // over its rings. This branch owns the only entropy consumer.
        let status = unsafe { read_volatile(common.as_ptr().wrapping_add(20)) };
        if status != 0 {
            return Err(Error::Setup);
        }
        let mut device = Self {
            pci,
            command,
            common,
            notify: NonNull::dangling(),
            sequence: 0,
            timeout_ticks,
        };
        if !device.reset() {
            return Err(Error::Setup);
        }
        if let Err(error) = device.configure(&bars) {
            device.write(20, device.read::<u8>(20) | FAILED);
            return Err(error);
        }
        Ok(device)
    }

    fn configure(&mut self, bars: &[Option<Bar>; 6]) -> Result<(), Error> {
        self.write(20, 1u8); // ACKNOWLEDGE
        self.write(20, 3u8); // ACKNOWLEDGE | DRIVER
        self.write(0, 1u32);
        if self.read::<u32>(4) & VERSION_1 == 0 {
            return Err(Error::Setup);
        }
        self.write(8, 0u32);
        self.write(12, 0u32);
        self.write(8, 1u32);
        self.write(12, VERSION_1);
        self.write(20, 3 | FEATURES_OK);
        if self.read::<u8>(20) & FEATURES_OK == 0 {
            return Err(Error::Setup);
        }
        self.write(22, 0u16); // requestq
        if self.read::<u16>(24) == 0 || self.read::<u16>(28) != 0 {
            return Err(Error::Setup);
        }
        self.notify = virtio_notify(self.pci, bars, self.read(30)).ok_or(Error::Setup)?;
        let queue = addr_of_mut!(QUEUE);
        // SAFETY: this device exclusively owns the fixed DMA reservation.
        let (descriptor, available, used, bytes) = unsafe {
            (
                dma(addr_of_mut!((*queue).descriptor))?,
                dma(addr_of_mut!((*queue).available))?,
                dma(addr_of_mut!((*queue).used))?,
                dma(addr_of_mut!((*queue).bytes))?,
            )
        };
        unsafe { write_volatile(addr_of_mut!((*queue).descriptor.address), bytes) };
        self.write(24, 1u16);
        for (offset, address) in [(32, descriptor), (40, available), (48, used)] {
            self.write(offset, address as u32);
            self.write(offset + 4, (address >> 32) as u32);
        }
        self.write(28, 1u16);
        // SAFETY: DMA addresses are published before enabling bus mastering.
        unsafe { self.pci.write_command(self.command | BUS_MASTER) };
        self.write(20, 3 | FEATURES_OK | DRIVER_OK);
        Ok(())
    }

    fn request(&mut self, output: &mut [u8]) -> Result<usize, Error> {
        let queue = addr_of_mut!(QUEUE);
        let requested = output.len().min(CHUNK_BYTES);
        let next = self.sequence.wrapping_add(1);
        // SAFETY: one descriptor is in flight. We only touch driver-owned
        // fields until the device publishes the used index.
        unsafe {
            write_volatile(addr_of_mut!((*queue).descriptor.length), requested as u32);
            barrier();
            write_volatile(addr_of_mut!((*queue).available.index), next);
            barrier();
            write_volatile(self.notify.as_ptr(), 0);
        }
        let start = ticks();
        loop {
            if self.read::<u8>(20) & DEVICE_NEEDS_RESET != 0 {
                return Err(Error::InvalidCompletion);
            }
            barrier();
            let used = unsafe { read_volatile(addr_of_mut!((*queue).used.index)) };
            if used != self.sequence {
                barrier();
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
                    // SAFETY: these bytes are within the completed DMA buffer.
                    *byte = unsafe {
                        read_volatile(addr_of_mut!((*queue).bytes).cast::<u8>().add(index))
                    };
                }
                self.sequence = next;
                return Ok(written);
            }
            if ticks().wrapping_sub(start) >= self.timeout_ticks {
                return Err(Error::TimedOut);
            }
            core::hint::spin_loop();
        }
    }

    fn reset(&self) -> bool {
        self.write(20, 0u8);
        let started = ticks();
        while self.read::<u8>(20) != 0 {
            if ticks().wrapping_sub(started) >= self.timeout_ticks {
                return false;
            }
            core::hint::spin_loop();
        }
        true
    }

    fn quarantine(&mut self) {
        self.reset();
        // SAFETY: if reset timed out, cut off bus mastering while all possible
        // outstanding targets remain pinned. This queue is never reused.
        unsafe { self.pci.write_command(self.command) };
        barrier();
    }
}

/// Copy up to 256 hardware bytes into the front of `output`.
///
/// A short completion is successful. The untouched suffix remains caller-owned.
/// An empty request returns zero. Device errors leave the output unchanged.
///
/// # Safety
/// Call only after LA platform setup, on the boot hart with interrupts masked.
/// Calls must not overlap or reenter, including from interrupt handlers.
pub(crate) unsafe fn fill(output: &mut [u8]) -> Result<usize, Error> {
    if output.is_empty() {
        return Ok(0);
    }
    // SAFETY: the caller guarantees exclusive, non-reentrant use.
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
                device.quarantine();
                *state = State::Failed(error);
                Err(error)
            }
        },
        State::Failed(error) => Err(*error),
        State::Uninitialized => unreachable!(),
    }
}

#[cfg(feature = "la-suite")]
enum BootKey {
    Uninitialized,
    Failed,
    Ready { key: [u8; 32], sequence: u64 },
}

#[cfg(feature = "la-suite")]
static mut BOOT_KEY: BootKey = BootKey::Uninitialized;

#[cfg(feature = "la-suite")]
/// Consume the host-provided device-tree seed before the kernel enables paging.
///
/// # Safety
/// Called once in direct addressing mode on the boot hart, with exclusive access
/// to QEMU virt's writable boot FDT slot (1 MiB immediately below the kernel).
pub(crate) unsafe fn init_fdt_seed(dtb: usize) {
    const SLOT_BYTES: usize = 1024 * 1024;
    // SAFETY: the board reserves and initializes this slot in low RAM.
    let slot = unsafe { core::slice::from_raw_parts_mut(dtb as *mut u8, SLOT_BYTES) };
    if let Some(key) = take_fdt_key(slot) {
        // SAFETY: the boot hart owns this state before the first ELF is loaded.
        unsafe { *addr_of_mut!(BOOT_KEY) = BootKey::Ready { key, sequence: 0 } };
        crate::println!("[la-entropy] exec seed ready: FDT /chosen/rng-seed");
    }
}

#[cfg(feature = "la-suite")]
fn take_fdt_key(slot: &mut [u8]) -> Option<[u8; 32]> {
    // Bound every header-supplied range to the declared blob first. This also
    // protects the vendored parser's u32 end-offset calculations from overflow.
    let header = slot.get(..40)?;
    let word = |offset| u32::from_be_bytes(header[offset..offset + 4].try_into().unwrap()) as usize;
    let size = word(4);
    if size < 40 || size > slot.len() || word(8) + word(36) > size || word(12) + word(32) > size {
        return None;
    }
    let tree = fdt::Fdt::new_unaligned_fallible(&slot[..size]).ok()?;
    let seed = tree
        .find_node("/chosen")
        .ok()??
        .raw_property("rng-seed")
        .ok()??
        .value;
    let key = (seed.len() >= 32 && seed.iter().any(|&byte| byte != 0))
        .then(|| crate::sha256::digest(seed));
    let offset = seed.as_ptr().addr() - slot.as_ptr().addr();
    let end = offset + seed.len();
    // The raw seed is no longer needed. The kernel's direct-map aliases are
    // PLV0-only and the FDT slot is excluded from PLV3 backing pages.
    for byte in &mut slot[offset..end] {
        // SAFETY: each byte is in the validated property and exclusively owned.
        unsafe { write_volatile(byte, 0) };
    }
    key
}

#[cfg(feature = "la-suite")]
fn boot_random() -> Result<Option<[u8; 16]>, &'static str> {
    unsafe extern "C" {
        // Writes the entire kernel-private seed only after the startup and
        // continuous health checks pass. Does not retain the output pointer.
        fn nailong_jitter_seed(output: *mut u8) -> i32;
    }
    // SAFETY: both ELF loading and VFS reads run on the boot hart with
    // PLV3 stopped. No interrupt handler or other hart accesses this state.
    let state = unsafe { &mut *addr_of_mut!(BOOT_KEY) };
    if matches!(state, BootKey::Uninitialized) {
        let mut key = [0u8; 32];
        // SAFETY: the collector has exclusive access to 32 writable bytes.
        let error = unsafe { nailong_jitter_seed(key.as_mut_ptr()) };
        *state = if error == 0 {
            crate::println!("[la-entropy] exec seed ready: CPU jitter");
            BootKey::Ready { key, sequence: 0 }
        } else {
            crate::println!("[la-entropy] CPU jitter unavailable ({})", error);
            BootKey::Failed
        };
    }

    let BootKey::Ready { key, sequence } = state else {
        // As on machines without a seed, omit AT_RANDOM. Never emit
        // predictable bytes or reset the sequence to service a failed read.
        return Ok(None);
    };
    *sequence = sequence
        .checked_add(1)
        .ok_or("exec random counter exhausted")?;
    Ok(Some(crate::sha256::exec_random_block(key, *sequence)))
}

/// Fill a VFS read from the boot key when the machine has no entropy device.
/// Each block consumes a fresh counter shared with ELF stack construction.
#[cfg(feature = "la-suite")]
pub(crate) fn read_boot_random(output: &mut [u8]) -> Result<usize, isize> {
    for chunk in output.chunks_mut(16) {
        let block = boot_random().map_err(|_| -5isize)?.ok_or(-19isize)?;
        chunk.copy_from_slice(&block[..chunk.len()]);
    }
    Ok(output.len())
}

/// The single-hart suite builds both initial and exec stacks while user
/// execution is stopped. Prefer the device when present, otherwise use
/// a boot key from the FDT seed or the CPU jitter collector.
#[cfg(feature = "la-suite")]
pub(crate) fn exec_random() -> Result<Option<[u8; 16]>, &'static str> {
    let mut bytes = [0; 16];
    let mut offset = 0;
    while offset < bytes.len() {
        // SAFETY: the boot hart owns the queue and has interrupts masked here.
        match unsafe { fill(&mut bytes[offset..]) } {
            Ok(count) => offset += count, // fill rejects zero and oversized completions
            Err(Error::Unavailable) => return boot_random(),
            Err(_) => return Err("LoongArch exec entropy read failed"),
        }
    }
    Ok(Some(bytes))
}

#[cfg(not(feature = "la-firstcase"))]
pub(crate) fn verify() {
    let mut first = [0x55; CHUNK_BYTES + 1];
    let mut second = [0xaa; CHUNK_BYTES + 1];
    // SAFETY: the boot probe is the only consumer, after platform init.
    unsafe {
        assert_eq!(fill(&mut []), Ok(0));
        match fill(&mut first) {
            Err(Error::Unavailable) => {
                crate::println!("[la-entropy] unavailable");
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
                        crate::println!("[la-entropy] verified bytes={} requests=2", count + other);
                    }
                    Err(Error::TimedOut) if count < CHUNK_BYTES => {
                        assert_eq!(second, [0xaa; CHUNK_BYTES + 1]);
                        assert_eq!(fill(&mut second), Err(Error::TimedOut));
                        crate::println!("[la-entropy] short-read bytes={}", count);
                        crate::println!("[la-entropy] timeout quarantined");
                    }
                    Err(error) => panic!("entropy second request: {error:?}"),
                }
            }
        }
    }
}

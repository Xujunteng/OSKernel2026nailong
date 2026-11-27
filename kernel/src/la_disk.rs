//! Single-hart, read-only source for LoongArch contest programs.
//! The filesystem parser is team C's shared ch5 EXT4 module. The PCI
//! transport uses VirtIO 1.2 split queues and VIRTIO_BLK_T_IN only.
use crate::la::mm::dma_address;
use core::arch::asm;
use core::mem::size_of;
use core::ptr::{NonNull, addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

#[path = "la/constant_clock.rs"]
mod clock;
#[path = "../../os/src/disk/ext4.rs"]
pub(crate) mod ext4;
#[path = "la_disk/pci.rs"]
mod pci;
#[path = "../../os/src/disk/sector_cache.rs"]
mod sector_cache;
use pci::Pci;
use sector_cache::SectorCache;
#[cfg(all(feature = "la-disk", not(feature = "la-firstcase")))]
mod probe;
#[cfg(all(feature = "la-disk", not(feature = "la-firstcase")))]
pub(super) use probe::run as verify;

const SECTOR: usize = 512;
const QSIZE: usize = 8;
const REQUEST_TIMEOUT_SECONDS: u64 = 5;
const RO: u32 = 1 << 5; // VIRTIO_BLK_F_RO
static TAKEN: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Default)]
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
    entries: [u16; QSIZE],
}

#[repr(C)]
struct Used {
    flags: u16,
    index: u16,
    entries: [[u32; 2]; QSIZE],
}

#[repr(C)]
struct Request {
    kind: u32,
    reserved: u32,
    sector: u64,
}

#[repr(C, align(16))]
struct Dma {
    descriptors: [Descriptor; QSIZE],
    avail: Available,
    used: Used,
    request: Request,
    data: [u8; SECTOR],
    status: u8,
}

// Zero is valid for all integer fields of the DMA ring and request.
static mut DMA: Dma = unsafe { core::mem::zeroed() };

fn dma<T>(ptr: *mut T) -> Result<u64, &'static str> {
    let ptr = NonNull::new(ptr.cast()).ok_or("null DMA buffer")?;
    dma_address(ptr, size_of::<T>()).ok_or("DMA buffer lies outside low RAM")
}

fn barrier() {
    // Order DMA memory and PCI accesses. Omit nomem so this also orders the compiler.
    unsafe { asm!("dbar 0", options(nostack)) }
}

pub(super) struct Disk {
    pci: Pci,
    notify: u32,
    sectors: u64,
    completed: u16,
    request_timeout: u64,
    failed: bool,
    cache: SectorCache,
}

impl Disk {
    pub(super) fn open() -> Result<Self, &'static str> {
        if TAKEN.swap(true, Ordering::AcqRel) {
            return Err("disk source has already been opened");
        }
        let request_timeout = clock::frequency()
            .and_then(|frequency| frequency.checked_mul(REQUEST_TIMEOUT_SECONDS))
            .ok_or("invalid LoongArch constant clock")?;
        let pci = Pci::discover()?;
        pci.write(20, 0u8);
        if !(0..10_000).any(|_| pci.read::<u8>(20) == 0) {
            return Err("device reset timed out");
        }
        pci.write(20, 1u8); // ACKNOWLEDGE
        pci.write(20, 3u8); // DRIVER
        pci.write(0, 1u32);
        if pci.read::<u32>(4) & 1 == 0 {
            return Err("device lacks VIRTIO_F_VERSION_1");
        }
        pci.write(0, 0u32);
        // The only available request is IN, including on a writable backend.
        let readonly = pci.read::<u32>(4) & RO;
        for (page, features) in [(0u32, readonly), (1, 1)] {
            pci.write(8, page);
            pci.write(12, features);
        }
        pci.write(20, 11u8); // FEATURES_OK
        if pci.read::<u8>(20) & 8 == 0 {
            return Err("virtio features rejected");
        }
        pci.write(22, 0u16);
        if usize::from(pci.read::<u16>(24)) < QSIZE || pci.read::<u16>(28) != 0 {
            return Err("queue 0 unavailable");
        }
        pci.write(24, QSIZE as u16);
        let memory = addr_of_mut!(DMA);
        // SAFETY: TAKEN serializes access; the static storage persists through
        // completion or timeout. Each full allocation is checked by dma().
        unsafe {
            for (reg, addr) in [
                (32, dma(addr_of_mut!((*memory).descriptors))?),
                (40, dma(addr_of_mut!((*memory).avail))?),
                (48, dma(addr_of_mut!((*memory).used))?),
            ] {
                pci.write(reg, addr as u32);
                pci.write(reg + 4, (addr >> 32) as u32);
            }
            // One permanent split chain: IN header -> writable sector -> writable status.
            let chain = [
                (
                    dma(addr_of_mut!((*memory).request))?,
                    size_of::<Request>() as u32,
                    1,
                    1,
                ),
                (dma(addr_of_mut!((*memory).data))?, SECTOR as u32, 3, 2),
                (dma(addr_of_mut!((*memory).status))?, 1, 2, 0),
            ];
            for (i, (address, length, flags, next)) in chain.into_iter().enumerate() {
                write_volatile(
                    addr_of_mut!((*memory).descriptors[i]),
                    Descriptor {
                        address,
                        length,
                        flags,
                        next,
                    },
                );
            }
            // Always poll; each entry in the zero-initialized avail ring identifies descriptor 0.
            write_volatile(addr_of_mut!((*memory).avail.flags), 1);
        }
        let notify = pci.notify_offset()?;
        barrier();
        pci.write(28, 1u16);
        pci.write(20, 15u8); // DRIVER_OK
        let sectors = pci.capacity()?;
        if sectors == 0 || sectors > u64::MAX / SECTOR as u64 {
            return Err("invalid block capacity");
        }
        crate::println!(
            "[la-disk] virtio-blk-pci readonly={} sectors={}",
            readonly != 0,
            sectors
        );
        Ok(Self {
            pci,
            notify,
            sectors,
            completed: 0,
            request_timeout,
            failed: false,
            cache: SectorCache::new(),
        })
    }

    /// Keep this filesystem and its single PCI queue alive across user exits.
    pub(super) fn mount(&mut self) -> Result<ext4::Ext4<'_, Self>, ext4::Error> {
        ext4::Ext4::open(self)
    }

    fn cached_sector(&mut self, sector: u64) -> Result<&[u8; SECTOR], ext4::Error> {
        if self.failed {
            return Err(ext4::Error::Io);
        }
        if self.cache.get(sector).is_none() {
            let mut bytes = [0; SECTOR];
            self.read_sector(sector, &mut bytes)?;
            self.cache.insert(sector, bytes);
        }
        Ok(self.cache.get(sector).expect("cached sector"))
    }

    fn read_sector(&mut self, sector: u64, dst: &mut [u8; SECTOR]) -> Result<(), ext4::Error> {
        let next = self.completed.wrapping_add(1);
        let memory = addr_of_mut!(DMA);
        // Once a request fails, keep the queue unusable. A timed-out request
        // can still own the DMA buffer while subsequent suite cases run.
        self.failed = true;
        // SAFETY: cached_sector only calls this with an idle, usable queue.
        // Static DMA remains valid even if the device is still active on return.
        unsafe {
            write_volatile(addr_of_mut!((*memory).request.sector), sector);
            write_volatile(addr_of_mut!((*memory).status), 0xff);
            barrier();
            write_volatile(addr_of_mut!((*memory).avail.index), next);
            barrier();
            self.pci.kick(self.notify);
            let start = clock::ticks();
            while read_volatile(addr_of_mut!((*memory).used.index)) == self.completed {
                if clock::ticks().wrapping_sub(start) >= self.request_timeout {
                    crate::println!(
                        "[la-disk] request timeout sector={} completed={}",
                        sector,
                        self.completed
                    );
                    return Err(ext4::Error::Io);
                }
                core::hint::spin_loop();
            }
            barrier();
            let index = usize::from(self.completed) % QSIZE;
            let observed = read_volatile(addr_of_mut!((*memory).used.index));
            let [id, length] = read_volatile(addr_of_mut!((*memory).used.entries[index]));
            let status = read_volatile(addr_of_mut!((*memory).status));
            if observed != next || id != 0 || length != SECTOR as u32 + 1 || status != 0 {
                crate::println!(
                    "[la-disk] bad completion sector={} expected={} observed={} id={} len={} status={}",
                    sector,
                    next,
                    observed,
                    id,
                    length,
                    status
                );
                return Err(ext4::Error::Io);
            }
            for (i, byte) in dst.iter_mut().enumerate() {
                *byte = read_volatile(addr_of_mut!((*memory).data[i]));
            }
        }
        self.completed = next;
        self.failed = false;
        Ok(())
    }
}

impl ext4::ReadAt for Disk {
    fn size_bytes(&self) -> u64 {
        self.sectors * SECTOR as u64
    }

    fn read_at(&mut self, mut offset: u64, mut dst: &mut [u8]) -> Result<(), ext4::Error> {
        if offset
            .checked_add(dst.len() as u64)
            .is_none_or(|end| end > self.size_bytes())
        {
            return Err(ext4::Error::Io);
        }
        while !dst.is_empty() {
            let start = offset as usize % SECTOR;
            let n = dst.len().min(SECTOR - start);
            let sector = self.cached_sector(offset / SECTOR as u64)?;
            dst[..n].copy_from_slice(&sector[start..start + n]);
            offset += n as u64;
            dst = &mut dst[n..];
        }
        Ok(())
    }
}

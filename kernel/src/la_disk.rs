//! Single-hart block device for LoongArch contest programs.
//! The filesystem parser is team C's shared ch5 EXT4 module. The PCI
//! transport uses VirtIO 1.2 split queues.
use crate::la::mm::dma_address;
use core::arch::asm;
use core::cell::RefCell;
use core::mem::size_of;
use core::ptr::{NonNull, addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::la::constant_clock as clock;
use ext4::ReadAt;
#[allow(dead_code)] // Block node and mount integration consumes this interface.
#[path = "../../os/src/disk/block.rs"]
pub(crate) mod block;
#[path = "../../os/src/disk/ext4.rs"]
pub(crate) mod ext4;
#[path = "la_disk/pci.rs"]
mod pci;
#[path = "../../os/src/disk/sector_cache.rs"]
mod sector_cache;
use pci::Pci;
use sector_cache::{
    BLOCK_BYTES, FLUSH, FLUSH_FEATURE, MAX_TRANSFER_BYTES, READ, READAHEAD_BLOCKS,
    SECTORS_PER_BLOCK, SectorCache, SectorView, WRITE,
};
#[cfg(all(feature = "la-disk", not(feature = "la-firstcase")))]
mod probe;
#[cfg(all(feature = "la-disk", not(feature = "la-firstcase")))]
pub(super) use probe::run as verify;

const SECTOR: usize = 512;
const QSIZE: usize = 8;
const REQUEST_TIMEOUT_SECONDS: u64 = 5;
const RO: u32 = 1 << 5; // VIRTIO_BLK_F_RO
const DEVICE_COUNT: usize = 2;
static TAKEN: [AtomicBool; DEVICE_COUNT] = [const { AtomicBool::new(false) }; DEVICE_COUNT];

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
    data: [u8; MAX_TRANSFER_BYTES],
    status: u8,
}

// Zero is valid for all integer fields of the DMA ring and request.
static mut DMA: [Dma; DEVICE_COUNT] = unsafe { core::mem::zeroed() };
// Repeated execs alternate a multi-MiB shell with unrelated programs.
// Keep the boot disk working set in BSS, not on the 64 KiB boot stack.
// Writes invalidate the same sector tags as on the smaller auxiliary disk.
#[cfg(feature = "la-suite")]
type BootCache = sector_cache::SectorStore<{ 8 * 1024 * 1024 / SECTOR }>;
#[cfg(not(feature = "la-suite"))]
type BootCache = SectorCache;
static mut BOOT_CACHE: BootCache = BootCache::new();
static mut AUX_CACHE: SectorCache = SectorCache::new();

fn dma<T>(ptr: *mut T) -> Result<u64, &'static str> {
    let ptr = NonNull::new(ptr.cast()).ok_or("null DMA buffer")?;
    dma_address(ptr, size_of::<T>()).ok_or("DMA buffer lies outside low RAM")
}

fn barrier() {
    // Order DMA memory and PCI accesses. Omit nomem so this also orders the compiler.
    unsafe { asm!("dbar 0", options(nostack)) }
}

/// A view of the one boot device. Each operation borrows the queue only for
/// its own I/O, so paging in a user buffer can run inside a file syscall.
pub(crate) struct Disk(usize);

struct DeviceCell(RefCell<Option<DiskDevice>>);

// SAFETY: Only the boot hart executes the disk suite. Device operations poll
// to completion with no user execution, interrupts touching the queue, or
// scheduling, and all accesses use the same RefCell borrow checks.
unsafe impl Sync for DeviceCell {}

static DEVICES: [DeviceCell; DEVICE_COUNT] =
    [const { DeviceCell(RefCell::new(None)) }; DEVICE_COUNT];

impl Disk {
    pub(super) fn open() -> Result<Self, &'static str> {
        Self::open_index(0)
    }

    fn open_index(index: usize) -> Result<Self, &'static str> {
        let disk = Self(index);
        let mut device = disk.device().borrow_mut();
        if device.is_none() {
            *device = Some(DiskDevice::open(index)?);
        }
        Ok(disk)
    }

    fn device(&self) -> &'static RefCell<Option<DiskDevice>> {
        &DEVICES[self.0].0
    }

    pub(super) fn mount(&mut self) -> Result<ext4::Ext4<'_, Self>, ext4::Error> {
        ext4::Ext4::open(self)
    }

    #[cfg(feature = "la-suite")]
    pub(crate) fn read_mapped(
        file: &ext4::MappedFile,
        offset: u64,
        page: &mut [u8; 4096],
    ) -> Result<(), ext4::Error> {
        file.read_page(&mut Self(0), offset, page)
    }
}

#[allow(dead_code)] // Used by follow-up VFS block node and mount code.
pub(crate) fn open_block(
    unit: block::Unit,
    partition: usize,
) -> Result<block::Volume<Disk>, ext4::Error> {
    let disk = Disk::open_index(unit.index()).map_err(|error| {
        if error == pci::DISK_ABSENT {
            ext4::Error::NotFound
        } else {
            ext4::Error::Io
        }
    })?;
    block::Volume::open(disk, unit, partition)
}

impl ReadAt for Disk {
    fn drop_read_cache(&mut self) {
        if let Some(disk) = self.device().borrow_mut().as_mut() {
            disk.cache.discard_clean();
        }
    }

    fn can_write(&self) -> bool {
        self.device()
            .borrow()
            .as_ref()
            .is_some_and(ReadAt::can_write)
    }

    fn write_sector(&mut self, sector: u64, data: &[u8; SECTOR]) -> Result<(), ext4::Error> {
        self.device()
            .borrow_mut()
            .as_mut()
            .ok_or(ext4::Error::Io)?
            .write_sector(sector, data)
    }

    fn flush(&mut self) -> Result<(), ext4::Error> {
        self.device()
            .borrow_mut()
            .as_mut()
            .ok_or(ext4::Error::Io)?
            .flush()
    }

    fn size_bytes(&self) -> u64 {
        self.device()
            .borrow()
            .as_ref()
            .map_or(0, ReadAt::size_bytes)
    }

    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<(), ext4::Error> {
        self.device()
            .borrow_mut()
            .as_mut()
            .ok_or(ext4::Error::Io)?
            .read_at(offset, out)
    }
}

struct DiskDevice {
    pci: Pci,
    dma: *mut Dma,
    notify: u32,
    sectors: u64,
    completed: u16,
    request_timeout: u64,
    failed: bool,
    writable: bool,
    read_data: Descriptor,
    status: Descriptor,
    cache: &'static mut SectorView,
}

impl DiskDevice {
    fn open(index: usize) -> Result<Self, &'static str> {
        let taken = &TAKEN[index];
        if taken.load(Ordering::Acquire) {
            return Err("disk source has already been opened");
        }
        let request_timeout = clock::frequency()
            .and_then(|frequency| frequency.checked_mul(REQUEST_TIMEOUT_SECONDS))
            .ok_or("invalid LoongArch constant clock")?;
        let pci = Pci::discover(index)?;
        taken.store(true, Ordering::Release);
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
        let features = pci.read::<u32>(4);
        let readonly = features & RO;
        let writable = readonly == 0 && features & FLUSH_FEATURE != 0;
        let block_features = readonly | if writable { FLUSH_FEATURE } else { 0 };
        for (page, features) in [(0u32, block_features), (1, 1)] {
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
        // SAFETY: the index came from the device cell and claims its own DMA.
        let memory = unsafe { addr_of_mut!(DMA).cast::<Dma>().add(index) };
        // SAFETY: TAKEN serializes access; the static storage persists through
        // completion or timeout. Each full allocation is checked by dma().
        let (read_data, status) = unsafe {
            for (reg, addr) in [
                (32, dma(addr_of_mut!((*memory).descriptors))?),
                (40, dma(addr_of_mut!((*memory).avail))?),
                (48, dma(addr_of_mut!((*memory).used))?),
            ] {
                pci.write(reg, addr as u32);
                pci.write(reg + 4, (addr >> 32) as u32);
            }
            write_volatile(
                addr_of_mut!((*memory).descriptors[0]),
                Descriptor {
                    address: dma(addr_of_mut!((*memory).request))?,
                    length: size_of::<Request>() as u32,
                    flags: 1,
                    next: 1,
                },
            );
            let data = Descriptor {
                address: dma(addr_of_mut!((*memory).data))?,
                length: BLOCK_BYTES as u32,
                flags: 3,
                next: 2,
            };
            let status = Descriptor {
                address: dma(addr_of_mut!((*memory).status))?,
                length: 1,
                flags: 2,
                next: 0,
            };
            write_volatile(addr_of_mut!((*memory).descriptors[2]), status);
            // Always poll; zeroed avail entries all refer to descriptor 0.
            write_volatile(addr_of_mut!((*memory).avail.flags), 1);
            (data, status)
        };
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
        // SAFETY: this device exclusively owns the cache matching its DMA index.
        let cache: &mut SectorView = unsafe {
            match index {
                0 => &mut *addr_of_mut!(BOOT_CACHE),
                1 => &mut *addr_of_mut!(AUX_CACHE),
                _ => unreachable!("device index checked at open"),
            }
        };
        Ok(Self {
            pci,
            dma: memory,
            notify,
            sectors,
            completed: 0,
            request_timeout,
            failed: false,
            writable,
            read_data,
            status,
            cache,
        })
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
        self.request(READ, sector, SECTOR, None)?;
        // SAFETY: the completed read returned ownership of the static DMA buffer.
        unsafe { *dst = read_volatile(addr_of_mut!((*self.dma).data).cast()) };
        Ok(())
    }

    fn read_blocks(&mut self, sector: u64, dst: &mut [u8]) -> Result<(), ext4::Error> {
        debug_assert!(
            !dst.is_empty()
                && dst.len().is_multiple_of(BLOCK_BYTES)
                && dst.len() <= MAX_TRANSFER_BYTES
        );
        if self.failed {
            return Err(ext4::Error::Io);
        }
        if self.cache.copy_sectors(sector, dst) {
            return Ok(());
        }
        let max_sectors = self.sectors.saturating_sub(sector);
        let avail_blocks = (max_sectors / SECTORS_PER_BLOCK as u64) as usize;
        let requested_blocks = dst.len() / BLOCK_BYTES;
        let fetch_blocks = requested_blocks
            .clamp(READAHEAD_BLOCKS, MAX_TRANSFER_BYTES / BLOCK_BYTES)
            .min(avail_blocks.max(requested_blocks));
        let fetch_bytes = fetch_blocks * BLOCK_BYTES;
        self.request(READ, sector, fetch_bytes, None)?;
        // SAFETY: completion and its memory barrier returned ownership of the
        // static DMA buffer. Copy out the requested prefix and cache the window.
        unsafe {
            let dma_ptr = core::ptr::addr_of!((*self.dma).data).cast::<u8>();
            core::ptr::copy_nonoverlapping(dma_ptr, dst.as_mut_ptr(), dst.len());
            let fetched = core::slice::from_raw_parts(dma_ptr, fetch_bytes);
            self.cache.insert_sectors(sector, fetched);
        }
        Ok(())
    }

    fn request(
        &mut self,
        kind: u32,
        sector: u64,
        length: usize,
        input: Option<&[u8; SECTOR]>,
    ) -> Result<(), ext4::Error> {
        if self.failed
            || (kind != READ && !self.writable)
            || (kind != FLUSH
                && sector
                    .checked_add((length / SECTOR) as u64)
                    .is_none_or(|end| end > self.sectors))
        {
            return Err(ext4::Error::Io);
        }
        let next = self.completed.wrapping_add(1);
        let memory = self.dma;
        // Once a request fails, keep the queue unusable. A timed-out request
        // can still own the DMA buffer while subsequent suite cases run.
        self.failed = true;
        // SAFETY: the completed request released the DMA buffers or failed is set.
        // Static DMA remains valid even if the device is still active on return.
        unsafe {
            let descriptor = match kind {
                FLUSH => self.status,
                WRITE => Descriptor {
                    flags: 1,
                    length: length as u32,
                    ..self.read_data
                },
                _ => Descriptor {
                    length: length as u32,
                    ..self.read_data
                },
            };
            write_volatile(addr_of_mut!((*memory).descriptors[1]), descriptor);
            if let Some(data) = input {
                write_volatile(addr_of_mut!((*memory).data).cast(), *data);
            }
            write_volatile(addr_of_mut!((*memory).request.kind), kind);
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
            let expected_length = if kind == READ {
                descriptor.length + 1
            } else {
                1
            };
            if observed != next || id != 0 || length != expected_length || status != 0 {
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
        }
        self.completed = next;
        self.failed = false;
        Ok(())
    }
}

impl ReadAt for DiskDevice {
    fn can_write(&self) -> bool {
        self.writable
    }

    fn write_sector(&mut self, sector: u64, data: &[u8; SECTOR]) -> Result<(), ext4::Error> {
        self.cache.invalidate(sector);
        self.request(WRITE, sector, SECTOR, Some(data))
    }

    fn flush(&mut self) -> Result<(), ext4::Error> {
        self.request(FLUSH, 0, 0, None)
    }

    fn size_bytes(&self) -> u64 {
        self.sectors * SECTOR as u64
    }

    fn read_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), ext4::Error> {
        if offset
            .checked_add(dst.len() as u64)
            .is_none_or(|end| end > self.size_bytes())
        {
            return Err(ext4::Error::Io);
        }
        let mut done = 0;
        while done < dst.len() {
            let position = offset + done as u64;
            let remaining = dst.len() - done;
            if position.is_multiple_of(SECTOR as u64) && remaining >= BLOCK_BYTES {
                let chunk = (remaining / BLOCK_BYTES * BLOCK_BYTES).min(MAX_TRANSFER_BYTES);
                self.read_blocks(position / SECTOR as u64, &mut dst[done..done + chunk])?;
                done += chunk;
                continue;
            }
            let start = position as usize % SECTOR;
            let count = (dst.len() - done).min(SECTOR - start);
            let sector = self.cached_sector(position / SECTOR as u64)?;
            dst[done..done + count].copy_from_slice(&sector[start..start + count]);
            done += count;
        }
        Ok(())
    }
}

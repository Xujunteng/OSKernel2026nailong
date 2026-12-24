//! Reused from team C: Xujunteng/OSKernel2026nailong@881fa4f5b7d1fdeb55b04516b2e002cdc16c8f4b, kernel/src/virtio_blk.rs.
//! GPL-3.0-only; adapted 2026-11-17 for ch5 identity-mapped kernel RAM.
//! Synchronous VirtIO MMIO v1 block transport for QEMU virt.
//! ABI: OASIS VirtIO 1.2, sections 2.7, 4.2.4 and 5.2. No imported driver.
//! Single hart, bare addressing and coherent QEMU RAM; no allocator or IRQs.
use super::sector_cache::{
    BLOCK_BYTES, FLUSH, FLUSH_FEATURE, MAX_TRANSFER_BYTES, READ, READAHEAD_BLOCKS,
    SECTORS_PER_BLOCK, SectorCache, WRITE,
};
use core::arch::asm;
use core::ptr::{addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

pub const SECTOR_SIZE: usize = 512;
const QUEUE_SIZE: u16 = 8;
const AVAIL: usize = 16 * QUEUE_SIZE as usize;
const USED: usize = 4096;
const READ_ONLY: u32 = 1 << 5;
const DEVICES: usize = 2;
static TAKEN: [AtomicBool; DEVICES] = [const { AtomicBool::new(false) }; DEVICES];

#[derive(Debug)]
pub enum Error {
    NotFound,
    AlreadyInitialized,
    UnsupportedVersion,
    BadQueue,
    OutOfRange,
    Timeout,
    BadCompletion,
    Io,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Descriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

#[repr(C)]
struct Request {
    kind: u32,
    reserved: u32,
    sector: u64,
}

#[repr(C, align(4096))]
struct Dma {
    queue: [u8; 8192],
    request: Request,
    data: [u8; MAX_TRANSFER_BYTES],
    status: u8,
}

static mut DMA: [Dma; DEVICES] = [const {
    Dma {
        queue: [0; 8192],
        request: Request {
            kind: 0,
            reserved: 0,
            sector: 0,
        },
        data: [0; MAX_TRANSFER_BYTES],
        status: 0xff,
    }
}; DEVICES];
static mut CACHE: [SectorCache; DEVICES] = [const { SectorCache::new() }; DEVICES];

pub struct BlockDevice {
    base: usize,
    dma: *mut Dma,
    capacity: u64,
    completed: u16,
    failed: bool,
    writable: bool,
    cache: &'static mut SectorCache,
}

// SAFETY: each BlockDevice handle exclusively owns its indexed static DMA
// area (TAKEN rejects a second handle). Moving that owner does not create aliases;
// all requests require &mut self. The pointer is never to thread-local memory.
// This permits storage in the ch5 single-hart lazy cell; this is not SMP support.
unsafe impl Send for BlockDevice {}

fn barrier() {
    // Orders normal DMA memory and MMIO, also serving as a compiler barrier.
    unsafe { asm!("fence iorw, iorw", options(nostack)) };
}

fn ticks() -> u64 {
    let value: u64;
    // QEMU virt's timebase is 10 MHz, independent of instruction throughput.
    unsafe { asm!("rdtime {}", out(reg) value, options(nomem, nostack)) };
    value
}

impl BlockDevice {
    fn reg(&self, offset: usize) -> u32 {
        // SAFETY: discovery restricts base to QEMU virt's mapped MMIO slots.
        unsafe { read_volatile((self.base + offset) as *const u32) }
    }

    fn set_reg(&self, offset: usize, value: u32) {
        // SAFETY: register offsets come from the legacy VirtIO MMIO ABI.
        unsafe { write_volatile((self.base + offset) as *mut u32, value) };
    }

    pub fn discover(index: usize) -> Result<Self, Error> {
        let taken = TAKEN.get(index).ok_or(Error::NotFound)?;
        let base = (1..=8)
            .map(|slot| 0x1000_0000 + slot * 0x1000)
            .filter(|base| {
                // SAFETY: these eight QEMU virt MMIO windows always exist.
                let addr = crate::board::register(*base);
                unsafe {
                    read_volatile(addr as *const u32) == 0x7472_6976
                        && read_volatile((addr + 8) as *const u32) == 2
                }
            })
            .nth(index)
            .ok_or(Error::NotFound)?;
        if taken.swap(true, Ordering::AcqRel) {
            return Err(Error::AlreadyInitialized);
        }
        // SAFETY: a bounded index and TAKEN give each disk exclusive and
        // persistent DMA and cache storage, including after queue timeout.
        let (dma, cache) = unsafe {
            (
                addr_of_mut!(DMA).cast::<Dma>().add(index),
                &mut *addr_of_mut!(CACHE).cast::<SectorCache>().add(index),
            )
        };
        let mut disk = Self {
            base: crate::board::register(base),
            dma,
            capacity: 0,
            completed: 0,
            failed: false,
            writable: false,
            cache,
        };
        if disk.reg(4) != 1 {
            return Err(Error::UnsupportedVersion);
        }
        disk.set_reg(0x70, 0);
        barrier();
        if disk.reg(0x70) != 0 {
            return Err(Error::BadQueue);
        }
        disk.set_reg(0x70, 1); // ACKNOWLEDGE
        disk.set_reg(0x70, 3); // DRIVER
        disk.set_reg(0x14, 0);
        let features = disk.reg(0x10);
        let readonly = features & READ_ONLY;
        disk.writable = readonly == 0 && features & FLUSH_FEATURE != 0;
        disk.set_reg(0x24, 0);
        disk.set_reg(
            0x20,
            readonly | if disk.writable { FLUSH_FEATURE } else { 0 },
        );
        disk.set_reg(0x28, 4096);
        disk.set_reg(0x30, 0);
        if disk.reg(0x34) < u32::from(QUEUE_SIZE) || disk.reg(0x40) != 0 {
            return Err(Error::BadQueue);
        }
        // SAFETY: TAKEN grants exclusive access to this static DMA allocation.
        // The linker places it in bare, identity-addressed RAM for its lifetime.
        unsafe { write_volatile(addr_of_mut!((*disk.dma).queue), [0; 8192]) };
        disk.set_reg(0x38, u32::from(QUEUE_SIZE));
        disk.set_reg(0x3c, 4096);
        barrier();
        disk.set_reg(0x40, (disk.dma as usize >> 12) as u32);
        disk.capacity = u64::from(disk.reg(0x100)) | (u64::from(disk.reg(0x104)) << 32);
        disk.set_reg(0x70, 7); // DRIVER_OK; legacy MMIO has no FEATURES_OK step.
        crate::println!(
            "[disk] virtio-blk mmio={:#x} version=1 readonly={} sectors={}",
            base,
            readonly != 0,
            disk.capacity
        );
        Ok(disk)
    }

    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    pub(super) fn discard_clean(&mut self) {
        self.cache.discard_clean();
    }

    /// 先检查设备状态，再查询缓存。未命中时只有完整读取成功才能发布标签，
    /// 避免下一次调用把失败请求留下的临时缓冲区当成有效扇区。
    pub(super) fn cached_sector(&mut self, sector: u64) -> Result<&[u8; SECTOR_SIZE], Error> {
        if self.failed {
            return Err(Error::Io);
        }
        if self.cache.get(sector).is_none() {
            let mut bytes = [0; SECTOR_SIZE];
            self.read_sector(sector, &mut bytes)?;
            self.cache.insert(sector, bytes);
        }
        Ok(self.cache.get(sector).expect("cached sector"))
    }

    pub fn read_sector(
        &mut self,
        sector: u64,
        output: &mut [u8; SECTOR_SIZE],
    ) -> Result<(), Error> {
        self.request(READ, sector, SECTOR_SIZE, None)?;
        // SAFETY: the completed read returned ownership of the static DMA buffer.
        unsafe { *output = read_volatile(addr_of_mut!((*self.dma).data).cast()) };
        Ok(())
    }

    pub(super) fn read_blocks(&mut self, sector: u64, out: &mut [u8]) -> Result<(), Error> {
        debug_assert!(
            !out.is_empty()
                && out.len().is_multiple_of(BLOCK_BYTES)
                && out.len() <= MAX_TRANSFER_BYTES
        );
        if self.failed {
            return Err(Error::Io);
        }
        if self.cache.copy_sectors(sector, out) {
            return Ok(());
        }
        let max_sectors = self.capacity.saturating_sub(sector);
        let avail_blocks = (max_sectors / SECTORS_PER_BLOCK as u64) as usize;
        let requested_blocks = out.len() / BLOCK_BYTES;
        let fetch_blocks = requested_blocks
            .clamp(READAHEAD_BLOCKS, MAX_TRANSFER_BYTES / BLOCK_BYTES)
            .min(avail_blocks.max(requested_blocks));
        let fetch_bytes = fetch_blocks * BLOCK_BYTES;
        self.request(READ, sector, fetch_bytes, None)?;
        // SAFETY: completion and its memory barrier returned ownership of the
        // static DMA buffer. Copy out the requested prefix and cache the window.
        unsafe {
            let dma_ptr = core::ptr::addr_of!((*self.dma).data).cast::<u8>();
            core::ptr::copy_nonoverlapping(dma_ptr, out.as_mut_ptr(), out.len());
            let fetched = core::slice::from_raw_parts(dma_ptr, fetch_bytes);
            self.cache.insert_sectors(sector, fetched);
        }
        Ok(())
    }

    pub(super) fn can_write(&self) -> bool {
        self.writable
    }

    pub(super) fn write_sector(
        &mut self,
        sector: u64,
        data: &[u8; SECTOR_SIZE],
    ) -> Result<(), Error> {
        self.cache.invalidate(sector);
        self.request(WRITE, sector, SECTOR_SIZE, Some(data))
    }

    pub(super) fn flush(&mut self) -> Result<(), Error> {
        self.request(FLUSH, 0, 0, None)
    }

    fn request(
        &mut self,
        kind: u32,
        sector: u64,
        length: usize,
        input: Option<&[u8; SECTOR_SIZE]>,
    ) -> Result<(), Error> {
        if kind != READ && !self.writable {
            return Err(Error::Io);
        }
        if kind != FLUSH
            && sector
                .checked_add((length / SECTOR_SIZE) as u64)
                .is_none_or(|end| end > self.capacity)
        {
            return Err(Error::OutOfRange);
        }
        if self.failed {
            return Err(Error::Io);
        }
        // SAFETY: &mut self serializes the one outstanding request. All DMA
        // pointers belong to our static allocation and remain live on timeout.
        unsafe {
            let memory = self.dma;
            let queue = addr_of_mut!((*memory).queue).cast::<u8>();
            write_volatile(
                addr_of_mut!((*memory).request),
                Request {
                    kind,
                    reserved: 0,
                    sector,
                },
            );
            write_volatile(addr_of_mut!((*memory).status), 0xff);
            if let Some(data) = input {
                write_volatile(addr_of_mut!((*memory).data).cast(), *data);
            }
            let descriptors = [
                Descriptor {
                    address: addr_of_mut!((*memory).request) as u64,
                    length: 16,
                    flags: 1,
                    next: 1,
                },
                Descriptor {
                    address: addr_of_mut!((*memory).data) as u64,
                    length: length as u32,
                    flags: if kind == READ { 3 } else { 1 },
                    next: 2,
                },
                Descriptor {
                    address: addr_of_mut!((*memory).status) as u64,
                    length: 1,
                    flags: 2,
                    next: 0,
                },
            ];
            let [header, data, status] = descriptors;
            let first = queue.cast::<Descriptor>();
            write_volatile(first, header);
            write_volatile(first.add(1), if kind == FLUSH { status } else { data });
            write_volatile(first.add(2), status);
            write_volatile(
                queue
                    .add(AVAIL + 4 + usize::from(self.completed % QUEUE_SIZE) * 2)
                    .cast::<u16>(),
                0,
            );
            barrier();
            let next = self.completed.wrapping_add(1);
            write_volatile(queue.add(AVAIL + 2).cast::<u16>(), next);
            barrier();
            self.set_reg(0x50, 0);
            let start = ticks();
            while read_volatile(queue.add(USED + 2).cast::<u16>()) == self.completed {
                if ticks().wrapping_sub(start) > 50_000_000 {
                    self.failed = true;
                    self.set_reg(0x70, self.reg(0x70) | 0x80);
                    return Err(Error::Timeout);
                }
                core::hint::spin_loop();
            }
            barrier();
            let used = USED + 4 + usize::from(self.completed % QUEUE_SIZE) * 8;
            let id = read_volatile(queue.add(used).cast::<u32>());
            let used_index = read_volatile(queue.add(USED + 2).cast::<u16>());
            // The legacy VirtIO block ABI does not guarantee used.length.
            if id != 0 || used_index != next {
                self.failed = true;
                return Err(Error::BadCompletion);
            }
            self.completed = next;
            let status = read_volatile(addr_of_mut!((*memory).status));
            self.set_reg(0x64, self.reg(0x60));
            if status != 0 {
                return Err(Error::Io);
            }
        }
        Ok(())
    }
}

//! Single-hart, read-only disk source for B's LoongArch first case.
//! The filesystem parser is team C's shared ch5 EXT4 module. The PCI
//! transport uses VirtIO 1.2 split queues and VIRTIO_BLK_T_IN only.
use core::arch::asm;
use core::fmt;
use core::mem::size_of;
use core::ptr::{addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

#[path = "../../os/src/disk/ext4.rs"]
mod ext4;
#[path = "la_disk/pci.rs"]
mod pci;
use pci::Pci;

const SECTOR: usize = 512;
const QSIZE: usize = 8;
const RO: u32 = 1 << 5; // VIRTIO_BLK_F_RO
static TAKEN: AtomicBool = AtomicBool::new(false);

pub enum Error {
    Transport(&'static str),
    Filesystem(ext4::Error),
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(message) => f.write_str(message),
            Self::Filesystem(cause) => write!(f, "EXT4: {cause:?}"),
        }
    }
}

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

fn barrier() {
    // Order DMA memory and PCI accesses. Omit nomem so this also orders the compiler.
    unsafe { asm!("dbar 0", options(nostack)) }
}

struct Disk {
    pci: Pci,
    notify: u32,
    sectors: u64,
    completed: u16,
}

impl Disk {
    fn open() -> Result<Self, &'static str> {
        if TAKEN.swap(true, Ordering::AcqRel) {
            return Err("disk source has already been opened");
        }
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
        if pci.read::<u32>(4) & RO == 0 {
            return Err("attach the image readonly=on");
        }
        for (page, features) in [(0u32, RO), (1, 1)] {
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
        // SAFETY: TAKEN serializes access; static storage has identity-mapped
        // physical DMA addresses and persists through completion or timeout.
        unsafe {
            for (reg, addr) in [
                (32, addr_of_mut!((*memory).descriptors) as u64),
                (40, addr_of_mut!((*memory).avail) as u64),
                (48, addr_of_mut!((*memory).used) as u64),
            ] {
                pci.write(reg, addr as u32);
                pci.write(reg + 4, (addr >> 32) as u32);
            }
            // One permanent split chain: IN header -> writable sector -> writable status.
            let chain = [
                (
                    addr_of_mut!((*memory).request) as u64,
                    size_of::<Request>() as u32,
                    1,
                    1,
                ),
                (addr_of_mut!((*memory).data) as u64, SECTOR as u32, 3, 2),
                (addr_of_mut!((*memory).status) as u64, 1, 2, 0),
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
        crate::println!("[la-disk] virtio-blk-pci readonly=true sectors={}", sectors);
        Ok(Self {
            pci,
            notify,
            sectors,
            completed: 0,
        })
    }

    fn read_sector(
        &mut self,
        sector: u64,
        offset: usize,
        dst: &mut [u8],
    ) -> Result<(), ext4::Error> {
        let next = self.completed.wrapping_add(1);
        let memory = addr_of_mut!(DMA);
        // SAFETY: a single request is in flight. No DMA storage can move or be
        // freed. Upon failure read_at propagates immediately and the driver is dropped.
        unsafe {
            write_volatile(addr_of_mut!((*memory).request.sector), sector);
            write_volatile(addr_of_mut!((*memory).status), 0xff);
            barrier();
            write_volatile(addr_of_mut!((*memory).avail.index), next);
            barrier();
            self.pci.kick(self.notify);
            if !(0..10_000_000)
                .any(|_| read_volatile(addr_of_mut!((*memory).used.index)) != self.completed)
            {
                return Err(ext4::Error::Io);
            }
            barrier();
            let index = usize::from(self.completed) % QSIZE;
            if read_volatile(addr_of_mut!((*memory).used.index)) != next
                || read_volatile(addr_of_mut!((*memory).used.entries[index][0])) != 0
                || read_volatile(addr_of_mut!((*memory).used.entries[index][1]))
                    != SECTOR as u32 + 1
                || read_volatile(addr_of_mut!((*memory).status)) != 0
            {
                return Err(ext4::Error::Io);
            }
            for (i, byte) in dst.iter_mut().enumerate() {
                *byte = read_volatile(addr_of_mut!((*memory).data[offset + i]));
            }
        }
        self.completed = next;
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
            self.read_sector(offset / SECTOR as u64, start, &mut dst[..n])?;
            offset += n as u64;
            dst = &mut dst[n..];
        }
        Ok(())
    }
}

/// Read the program through C's on-disk directory/extent and checksum checks.
/// Called once during boot while kernel pointers still equal physical addresses.
pub fn read_write(output: &mut [u8]) -> Result<usize, Error> {
    let mut disk = Disk::open().map_err(Error::Transport)?;
    let mut fs = ext4::Ext4::open(&mut disk).map_err(Error::Filesystem)?;
    let (_, count) = fs
        .read_file("/musl/basic/write", output)
        .map_err(Error::Filesystem)?;
    Ok(count)
}

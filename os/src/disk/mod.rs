//! Team B/C bridge to C's read-only EXT4 reader on the ch5 RV kernel.
//!
//! The driver owns static DMA buffers in identity-mapped RAM. Calls run on
//! one hart with no scheduling or interrupt-side disk access during a request.

#[allow(dead_code)] // Block node and mount integration consumes this interface.
pub(crate) mod block;
pub(crate) mod ext4;
#[cfg(feature = "disk-suite")]
mod rv_vfs;
#[cfg(feature = "disk-suite")]
pub(crate) use rv_vfs::resident_socket_io;
#[cfg(feature = "ltp-job-groups")]
pub(crate) use rv_vfs::{begin_scratch, take_scratch};
mod sector_cache;
#[cfg(feature = "disk-suite")]
#[path = "../../../common/linux_syslog.rs"]
pub(crate) mod syslog;
#[cfg(feature = "disk-suite")]
mod vfs;
mod virtio_blk;
#[cfg(feature = "disk-suite")]
pub(crate) use rv_vfs::{
    MappedNode, clone_files, commit_exec, discard_file_waiters, discard_group_file_waiters,
    exec_identity, exit_files, exit_thread_files, file_syscall, load_exec_at, load_exec_cached,
    load_user_bytes, prepare_exec_files, prepare_resident_batch, read_mapped_ext4, read_syslog,
    resident_fs, resident_lseek, resident_ram_iov, resident_ram_read, resident_ram_write,
    resident_seek_hint, resident_select, resident_stat, resident_statx, resident_sync,
    resident_zero_store, start_case, sync_current_memcg, sysinfo, write_core,
};

#[cfg(feature = "disk-suite")]
pub(crate) use vfs::memory::MemoryPages;
#[cfg(feature = "disk-suite")]
pub(crate) use vfs::{
    ExecIdentity, FileIdentity, FileInvalidation, FilePage, FileState, MAX_FDS, MAX_FILE_TABLES,
    MapObject, PROC_PID_MAX, ProcMaps, ProcStat, RESIDENT_FILE_BYTES, fast_copy_bytes,
    fast_zero_bytes,
};

use crate::sync::UPSafeCell;
use lazy_static::lazy_static;
use virtio_blk::BlockDevice;

/// Errors preserve transport/filesystem failures for loader diagnostics.
#[derive(Debug)]
pub enum Error {
    NotInitialized,
    AlreadyInitialized,
    Device(virtio_blk::Error),
    Filesystem(ext4::Error),
    #[cfg(not(feature = "disk-suite"))]
    SampleLength {
        actual: usize,
    },
    #[cfg(not(feature = "disk-firstcase"))]
    UnexpectedSectorRead,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NotInitialized => write!(f, "disk not initialized"),
            Self::AlreadyInitialized => write!(f, "disk already initialized"),
            Self::Device(error) => write!(f, "block device: {:?}", error),
            Self::Filesystem(error) => write!(f, "EXT4: {:?}", error),
            #[cfg(not(feature = "disk-suite"))]
            Self::SampleLength { actual } => write!(f, "sample size {}, expected 154", actual),
            #[cfg(not(feature = "disk-firstcase"))]
            Self::UnexpectedSectorRead => write!(f, "out-of-range sector read succeeded"),
        }
    }
}

lazy_static! {
    // SAFETY: boot and user syscall handling use this on one hart, without
    // scheduling during a device operation. No interrupt handler accesses DISK.
    static ref DISK: UPSafeCell<Option<BlockDevice>> = unsafe { UPSafeCell::new(None) };
    static ref AUXILIARY: UPSafeCell<Option<BlockDevice>> = unsafe { UPSafeCell::new(None) };
}

/// Discover one legacy MMIO disk, once per boot.
pub fn init() -> Result<(), Error> {
    let mut storage = DISK.exclusive_access();
    if storage.is_some() {
        return Err(Error::AlreadyInitialized);
    }
    *storage = Some(BlockDevice::discover(0).map_err(Error::Device)?);
    Ok(())
}

/// The VFS holds this handle across operations. Each operation borrows only
/// the selected disk while the boot hart is in kernel mode.
#[allow(dead_code)] // Used by follow-up VFS block node and mount code.
pub(crate) struct BlockHandle(block::Unit);

impl BlockHandle {
    fn storage(&self) -> &UPSafeCell<Option<BlockDevice>> {
        match self.0 {
            block::Unit::Primary => &DISK,
            block::Unit::Auxiliary => &AUXILIARY,
        }
    }
}

#[allow(dead_code)] // Used by follow-up VFS block node and mount code.
pub(crate) fn open_block(
    unit: block::Unit,
    partition: usize,
) -> Result<block::Volume<BlockHandle>, ext4::Error> {
    let disk = BlockHandle(unit);
    {
        let mut storage = disk.storage().exclusive_access();
        if storage.is_none() {
            *storage = Some(
                BlockDevice::discover(unit.index()).map_err(|error| match error {
                    virtio_blk::Error::NotFound => ext4::Error::NotFound,
                    _ => ext4::Error::Io,
                })?,
            );
        }
    }
    block::Volume::open(disk, unit, partition)
}

impl ext4::ReadAt for BlockHandle {
    fn drop_read_cache(&mut self) {
        if let Some(disk) = self.storage().exclusive_access().as_mut() {
            ext4::ReadAt::drop_read_cache(disk);
        }
    }

    fn size_bytes(&self) -> u64 {
        self.storage()
            .exclusive_access()
            .as_ref()
            .map_or(0, |disk| disk.size_bytes())
    }

    fn can_write(&self) -> bool {
        self.storage()
            .exclusive_access()
            .as_ref()
            .is_some_and(BlockDevice::can_write)
    }

    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<(), ext4::Error> {
        self.storage()
            .exclusive_access()
            .as_mut()
            .ok_or(ext4::Error::Io)?
            .read_at(offset, out)
    }

    fn write_sector(&mut self, sector: u64, data: &[u8; 512]) -> Result<(), ext4::Error> {
        let mut storage = self.storage().exclusive_access();
        ext4::ReadAt::write_sector(storage.as_mut().ok_or(ext4::Error::Io)?, sector, data)
    }

    fn flush(&mut self) -> Result<(), ext4::Error> {
        let mut storage = self.storage().exclusive_access();
        ext4::ReadAt::flush(storage.as_mut().ok_or(ext4::Error::Io)?)
    }
}

#[cfg(feature = "official")]
pub(crate) fn official_scripts() -> Result<alloc::vec::Vec<crate::suite::official::Script>, Error> {
    let mut storage = DISK.exclusive_access();
    let device = storage.as_mut().ok_or(Error::NotInitialized)?;
    let mut fs = ext4::Ext4::open_quiet(device).map_err(Error::Filesystem)?;
    crate::suite::official::discover(&mut fs).map_err(Error::Filesystem)
}

impl ext4::ReadAt for BlockDevice {
    fn drop_read_cache(&mut self) {
        self.discard_clean();
    }

    fn can_write(&self) -> bool {
        self.can_write()
    }

    fn write_sector(&mut self, sector: u64, data: &[u8; 512]) -> Result<(), ext4::Error> {
        self.write_sector(sector, data).map_err(|_| ext4::Error::Io)
    }

    fn flush(&mut self) -> Result<(), ext4::Error> {
        self.flush().map_err(|_| ext4::Error::Io)
    }

    fn size_bytes(&self) -> u64 {
        self.capacity().saturating_mul(512)
    }

    fn read_at(&mut self, offset: u64, output: &mut [u8]) -> Result<(), ext4::Error> {
        use sector_cache::{BLOCK_BYTES, MAX_TRANSFER_BYTES, SECTOR_BYTES};
        if offset
            .checked_add(output.len() as u64)
            .is_none_or(|end| end > self.size_bytes())
        {
            return Err(ext4::Error::Io);
        }
        let mut done = 0;
        while done < output.len() {
            let position = offset + done as u64;
            let remaining = output.len() - done;
            if position.is_multiple_of(SECTOR_BYTES as u64) && remaining >= BLOCK_BYTES {
                let chunk = (remaining / BLOCK_BYTES * BLOCK_BYTES).min(MAX_TRANSFER_BYTES);
                self.read_blocks(
                    position / SECTOR_BYTES as u64,
                    &mut output[done..done + chunk],
                )
                .map_err(|_| ext4::Error::Io)?;
                done += chunk;
                continue;
            }
            let sector = self
                .cached_sector(position / 512)
                .map_err(|_| ext4::Error::Io)?;
            let start = (position % 512) as usize;
            let count = core::cmp::min(512 - start, output.len() - done);
            output[done..done + count].copy_from_slice(&sector[start..start + count]);
            done += count;
        }
        Ok(())
    }
}

/// Fill caller-owned bytes with an entire regular file; return the valid length.
/// A too-small buffer is an explicit Filesystem(BufferTooSmall), never a short
/// success. A failed read may have partially written output: callers must ignore
/// all of its contents unless this function succeeds.
pub fn read_file(path: &str, output: &mut [u8]) -> Result<usize, Error> {
    let mut storage = DISK.exclusive_access();
    let disk = storage.as_mut().ok_or(Error::NotInitialized)?;
    let mut filesystem = ext4::Ext4::open(disk).map_err(Error::Filesystem)?;
    let (inode, length) = filesystem
        .read_file(path, output)
        .map_err(Error::Filesystem)?;
    crate::println!(
        "[disk] read_file path={} inode={} len={}",
        path,
        inode,
        length
    );
    Ok(length)
}

#[cfg(not(feature = "disk-suite"))]
fn export_bytes(label: &str, bytes: &[u8]) {
    crate::println!("[disk] {} begin len={}", label, bytes.len());
    for (index, chunk) in bytes.chunks(32).enumerate() {
        crate::print!("[disk] {} hex offset={:08x} ", label, index * 32);
        for byte in chunk {
            crate::print!("{:02x}", byte);
        }
        crate::println!("");
    }
    crate::println!("[disk] {} end", label);
}

/// Read and export all 512 bytes at LBA 2 through the ch5 block driver.
#[cfg(not(feature = "disk-firstcase"))]
pub fn validate_sector() -> Result<(), Error> {
    let mut storage = DISK.exclusive_access();
    let disk = storage.as_mut().ok_or(Error::NotInitialized)?;
    let mut sector = [0; 512];
    disk.read_sector(2, &mut sector).map_err(Error::Device)?;
    export_bytes("sector", &sector);
    match disk.read_sector(disk.capacity(), &mut sector) {
        Err(virtio_blk::Error::OutOfRange) => {
            crate::println!("[disk] out-of-range read rejected: OutOfRange");
            Ok(())
        }
        Err(error) => Err(Error::Device(error)),
        Ok(()) => Err(Error::UnexpectedSectorRead),
    }
}

/// Export C's actual sample bytes for the independent host SHA-256 check.
/// No expected script content is supplied to or substituted by the guest.
#[cfg(not(feature = "disk-suite"))]
pub fn validate_sample() -> Result<(), Error> {
    let mut bytes = [0; 4096];
    let length = read_file("/musl/basic_testcode.sh", &mut bytes)?;
    if length != 154 {
        return Err(Error::SampleLength { actual: length });
    }
    export_bytes("file", &bytes[..length]);
    match read_file("/musl/__nailong_missing_file__", &mut bytes) {
        Err(Error::Filesystem(ext4::Error::NotFound)) => {
            crate::println!("[disk] missing path rejected: NotFound");
        }
        Err(error) => return Err(error),
        Ok(_) => return Err(Error::Filesystem(ext4::Error::CorruptMetadata)),
    }
    crate::println!("[disk] sample export complete");
    Ok(())
}

// SPDX-License-Identifier: GPL-3.0-only
//! Filesystem and Linux fd operations shared by the suite runners.
//!
//! 路径解析确定本次查找的挂载点与节点。已打开的文件仍通过描述符表访问，
//! 删除目录项不能使持有中的文件或映射失效。排查回收顺序时，先核对描述符
//! 和映射保留的引用，再检查挂载回收与 RAM 页释放。
//! 快速路径的 `None` 表示交还普通路径。已经完成的短读、短写需直接返回，
//! 否则重试会重复推进偏移。
#[path = "vfs/blocks.rs"]
mod blocks;
#[path = "vfs/cgroup.rs"]
mod cgroup;
#[cfg(any(test, feature = "ltp-job-groups"))]
#[path = "vfs/job_tmp.rs"]
mod job_tmp;
#[path = "vfs/ramdisk.rs"]
mod ramdisk;
use super::ext4::{self, Ext4, Metadata, ReadAt};
use crate::linux_credentials::{Access, Credentials};
use core::{cell::RefCell, num::NonZeroU16, time::Duration};
#[path = "../../../common/linux_accounts.rs"]
mod accounts;
#[path = "vfs/coredump.rs"]
mod coredump;
#[path = "vfs/dir_index.rs"]
mod dir_index;
#[path = "vfs/dnotify.rs"]
mod dnotify;
#[path = "vfs/epoll.rs"]
mod epoll;
#[path = "vfs/eventfd.rs"]
mod eventfd;
#[path = "vfs/fanotify.rs"]
mod fanotify;
#[path = "vfs/inotify.rs"]
mod inotify;
#[path = "vfs/timerfd.rs"]
mod timerfd;
#[cfg(test)]
pub(crate) use timerfd::set_test_clocks;
#[path = "vfs/lease.rs"]
mod lease;
#[cfg(target_arch = "riscv64")]
pub(crate) use lease::PendingSignal;
#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
pub(crate) use lease::SignalTarget;
#[path = "vfs/link.rs"]
mod link;
use dir_index::DirIndex;
#[path = "vfs/ext2.rs"]
pub(crate) mod ext2;
#[path = "vfs/fat.rs"]
mod fat;
#[path = "vfs/fd_table.rs"]
mod fd_table;
pub(crate) use fd_table::ExecFiles;
#[path = "vfs/fifo.rs"]
mod fifo;
#[path = "vfs/file_copy.rs"]
mod file_copy;
#[path = "vfs/fs_context.rs"]
mod fs_context;
#[cfg(any(test, target_arch = "riscv64", target_arch = "loongarch64"))]
#[path = "vfs/handle.rs"]
mod handle;
#[path = "vfs/loopdev.rs"]
mod loopdev;
#[path = "vfs/mapping.rs"]
mod mapping;
#[cfg(any(test, target_arch = "riscv64", target_arch = "loongarch64"))]
pub(crate) use mapping::{FileIdentity, FileInvalidation, MappingSource};
#[path = "vfs/maps.rs"]
mod maps;
#[path = "vfs/memory.rs"]
pub(crate) mod memory;
#[path = "vfs/mount.rs"]
mod mount;
#[path = "vfs/overlay.rs"]
mod overlay;
#[path = "vfs/pipe.rs"]
mod pipe;
#[cfg(any(test, target_arch = "riscv64"))]
#[path = "vfs/pipe_readers.rs"]
mod pipe_readers;
#[cfg(any(test, target_arch = "riscv64"))]
pub(crate) use pipe_readers::{PipeReaders, PipeWake};
#[path = "vfs/process_vm.rs"]
mod process_vm;
#[path = "vfs/procfs.rs"]
mod procfs;
#[cfg(any(test, target_arch = "riscv64", target_arch = "loongarch64"))]
pub(crate) use maps::{MapObject, ProcMaps};
#[cfg(target_arch = "riscv64")]
pub(crate) use procfs::ProcStat;
#[path = "vfs/runtime.rs"]
mod runtime;
use pipe::{IoError, IoResult, PIPE_BUF, Pipes};
#[path = "vfs/permissions.rs"]
mod permissions;
#[path = "vfs/ram.rs"]
mod ram;
pub(crate) use ram::{fast_copy_bytes, fast_zero_bytes};

/// Batch-scoped cache for a regular RAM file descriptor during a single
/// non-blocking sequence. Invalidate on fd, mount, mapping or notification changes.
#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
#[derive(Clone, Copy)]
pub(crate) struct FastRamFd {
    fd: usize,
    slot: usize,
    node_index: usize,
    inode: u32,
    mount_root: u32,
    mount_limit: Option<usize>,
    can_read: bool,
    can_write: bool,
    atime_mode: u8,
}

#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
impl FastRamFd {
    #[inline]
    pub(crate) fn matches(&self, fd: usize) -> bool {
        self.fd == fd && fd != usize::MAX
    }

    pub(crate) const EMPTY: Self = Self {
        fd: usize::MAX,
        slot: 0,
        node_index: 0,
        inode: 0,
        mount_root: 0,
        mount_limit: None,
        can_read: false,
        can_write: false,
        atime_mode: 0,
    };
}
#[path = "vfs/record_lock.rs"]
mod record_lock;
#[path = "vfs/resident_path.rs"]
mod resident_path;
#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
pub(crate) use record_lock::is_blocking_record_lock;
pub(crate) use resident_path::PathWindow;
#[path = "vfs/rename.rs"]
mod rename;
#[path = "vfs/rtc.rs"]
pub(super) mod rtc;
#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
#[path = "vfs/rv_socket.rs"]
pub(crate) mod rv_socket;

#[cfg(target_arch = "loongarch64")]
pub(crate) use rtc::EntropySource;
#[cfg(any(test, target_arch = "riscv64", target_arch = "loongarch64"))]
#[path = "vfs/select.rs"]
pub(crate) mod select;
#[path = "vfs/socket_io.rs"]
mod socket_io;
#[path = "vfs/statfs.rs"]
mod statfs;
#[path = "vfs/sysv_sem.rs"]
mod sysv_sem;
#[path = "vfs/times.rs"]
mod times;
#[path = "vfs/unix.rs"]
mod unix;
#[path = "vfs/xattr.rs"]
mod xattr;
use ram::FIRST_INODE;
pub(crate) use ram::{FilePage, FilePages, RamStorage};

type Result<T> = core::result::Result<T, isize>;

const ENOENT: isize = -2;
const EIO: isize = -5;
const ENXIO: isize = -6;
const E2BIG: isize = -7;
const EBADF: isize = -9;
const EAGAIN: isize = -11;
const ENOMEM: isize = -12;
const EFAULT: isize = -14;
const EBUSY: isize = -16;
const EEXIST: isize = -17;
const EXDEV: isize = -18;
const ENODEV: isize = -19;
const ENOTDIR: isize = -20;
const EISDIR: isize = -21;
const EINVAL: isize = -22;
const ENFILE: isize = -23;
const EMFILE: isize = -24;
const ETXTBSY: isize = -26;
const ESPIPE: isize = -29;
const EROFS: isize = -30;
const ERANGE: isize = -34;
const ENAMETOOLONG: isize = -36;
const ELOOP: isize = -40;
const ENOTEMPTY: isize = -39;
const RAM_COOKIE: u64 = 1 << 32;
const ENOSYS: isize = -38;

const AT_FDCWD: isize = -100;
const CLOSE_RANGE_UNSHARE: u32 = 1 << 1;
const CLOSE_RANGE_CLOEXEC: u32 = 1 << 2;
const O_CREAT: usize = 0o100;
const O_EXCL: usize = 0o200;
const O_NOCTTY: usize = 0o400;
const O_TRUNC: usize = 0o1000;
const O_APPEND: usize = 0o2000;
const O_NONBLOCK: usize = 0o4000;
const O_DSYNC: usize = 0o10000;
const O_ASYNC: usize = 0o20000;
const O_DIRECT: usize = 0o40000;
const O_LARGEFILE: usize = 0o100000;
const O_DIRECTORY: usize = 0o200000;
const O_NOFOLLOW: usize = 0o400000;
const O_NOATIME: usize = 0o1000000;
const O_CLOEXEC: usize = 0o2000000;
const O_SYNC: usize = 0o4010000;
const O_PATH: usize = 0o10000000;
const O_TMPFILE_BIT: usize = 0o20000000;
const O_TMPFILE: usize = O_TMPFILE_BIT | O_DIRECTORY;
const RESOLVE_NO_XDEV: u64 = 0x01;
const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
const RESOLVE_NO_SYMLINKS: u64 = 0x04;
const RESOLVE_BENEATH: u64 = 0x08;
const RESOLVE_IN_ROOT: u64 = 0x10;
const RESOLVE_CACHED: u64 = 0x20;
const RESOLVE_KNOWN: u64 = RESOLVE_NO_XDEV
    | RESOLVE_NO_MAGICLINKS
    | RESOLVE_NO_SYMLINKS
    | RESOLVE_BENEATH
    | RESOLVE_IN_ROOT
    | RESOLVE_CACHED;

#[derive(Clone, Copy)]
struct Located {
    meta: Metadata,
    mount: u32,
}

impl core::ops::Deref for Located {
    type Target = Metadata;
    fn deref(&self) -> &Metadata {
        &self.meta
    }
}

impl Located {
    fn path(self) -> PathRef {
        PathRef {
            inode: self.inode,
            mount: self.mount,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PathRef {
    inode: u32,
    mount: u32,
}

const ROOT_PATH: PathRef = PathRef {
    inode: ext4::ROOT,
    mount: 1,
};

#[derive(Clone, Copy)]
struct ResolveOptions {
    access: Access,
    flags: u64,
    anchor: PathRef,
}

impl ResolveOptions {
    const NONE: Self = Self {
        flags: 0,
        anchor: ROOT_PATH,
        access: Access::Filesystem,
    };
}
const PIPE_FIRST_INODE: u32 = unix::FIRST_INODE - (2 * MAX_OPEN_FILES) as u32;
// Support at least 1024 descriptors per process (matching Linux default RLIMIT_NOFILE).
pub(crate) const MAX_FDS: usize = 1024;
const INLINE_FDS: usize = 64;
const FD_CHUNK_SIZE: usize = 64;
const HIGH_FD_CHUNKS: usize = (MAX_FDS - INLINE_FDS) / FD_CHUNK_SIZE;
const _: () = assert!(INLINE_FDS + HIGH_FD_CHUNKS * FD_CHUNK_SIZE == MAX_FDS);
#[cfg(target_arch = "loongarch64")]
const MAX_FILE_TABLES: usize = crate::la_user_cpu::SUITE_PROCESSES;
#[cfg(not(target_arch = "loongarch64"))]
pub(crate) const MAX_FILE_TABLES: usize = if cfg!(target_arch = "riscv64") {
    512
} else {
    128
};
// Keep enough global open-file descriptions so a single process can open up to
// MAX_FDS distinct files while parent/sibling tasks retain their own open files.
const MAX_OPEN_FILES: usize = 1088;
// Exclusive PID allocator limit shared by the disk-suite runners and procfs.
pub(crate) const PROC_PID_MAX: usize = 1 << 22;
// reset() prepares standard I/O before the first case PID is known.
const UNBOUND_PID: usize = usize::MAX;
const MAX_PATH: usize = 4096;
const IO_BYTES: usize = 4096;
// Bound work between interrupt/deadline checks. RAM I/O transfers straight
// to or from the validated buffer and never enlarges the scratch array.
#[cfg(any(target_arch = "riscv64", test))]
pub(crate) const RESIDENT_FILE_BYTES: usize = 4 * IO_BYTES;
const MAX_RW_COUNT: usize = 0x7fff_f000;
const POLLIN: u16 = 0x001;
const POLLOUT: u16 = 0x004;
const POLLERR: u16 = 0x008;
const POLLHUP: u16 = 0x010;
const POLLNVAL: u16 = 0x020;
const POLLRDNORM: u16 = 0x040;
const POLLWRNORM: u16 = 0x100;
const POLLRDHUP: u16 = 0x2000;

pub(crate) trait User {
    fn check(address: usize, len: usize, write: bool) -> bool;
    fn load(address: usize, output: &mut [u8]) -> Result<()>;
    fn store(address: usize, input: &[u8]) -> Result<()>;
    /// Zero `len` writable user bytes. Platforms may override to avoid reading a
    /// static zero buffer and to use unrolled word stores.
    fn zero_user(address: usize, len: usize) -> Result<()> {
        static ZERO: [u8; ram::BLOCK] = [0; ram::BLOCK];
        let mut done = 0;
        while done < len {
            let step = (len - done).min(ZERO.len());
            let dst = address.checked_add(done).ok_or(EFAULT)?;
            Self::store(dst, &ZERO[..step])?;
            done += step;
        }
        Ok(())
    }
    fn path(address: usize, output: &mut [u8]) -> Result<&str>;
    fn console_write(bytes: &[u8]);
    /// Can we copy this buffer without faulting back into the file cache?
    /// A false result selects staged I/O, never an early EFAULT.
    fn independent_ram_buffer(_ptr: usize, _len: usize, _store: bool) -> bool {
        false
    }
    /// RLIMIT_FSIZE in bytes, or RLIM_INFINITY when unlimited.
    fn fsize_limit() -> usize {
        usize::MAX
    }
    /// Exclusive upper bound for new descriptors in the calling process.
    fn nofile_limit() -> usize {
        MAX_FDS
    }
    /// Seconds since the Unix epoch and nanoseconds within that second.
    fn realtime() -> Option<(i64, u32)> {
        None
    }
}

#[derive(Clone, Copy)]
enum Object {
    Stdin,
    Console,
    PipeRead(usize),
    PipeWrite(usize),
    Fifo(pipe::FifoEnd),
    UnixStream(unix::Stream),
    UnixSocket(unix::BoundUnix),
    FsContext,
    MountNs(u32),
    EventFd(usize),
    Epoll(usize),
    TimerFd(usize),
    Inotify(usize),
    Fanotify(usize),
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    Socket(rv_socket::SocketFile),
    Node(u32),
}

impl Object {
    fn inode(self) -> Option<u32> {
        match self {
            Self::Node(inode) => Some(inode),
            Self::Fifo(end) => Some(end.inode),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AdvisoryLock {
    Unlocked,
    Shared,
    Exclusive,
}

#[derive(Clone, Copy)]
struct OpenFile {
    mount: u32,
    object: Object,
    // The registered driver of a character device, distinct from its inode.
    device: Option<u32>,
    flags: usize,
    offset: u64,
    references: usize,
    advisory_lock: AdvisoryLock,
    async_owner: lease::AsyncOwner,
    async_sig: u32,
    nonotify: bool,
    // Set only for non-proc, non-device regular file opens so SEEK_SET/SEEK_CUR
    // can update the open offset directly without redundant metadata/inode lookups.
    regular_seek: bool,
}

// Keep each per-process descriptor entry two bytes, including the empty value.
// Store a one-based open-file slot above the local close-on-exec flag.
#[derive(Clone, Copy)]
struct Fd(NonZeroU16);

const _: () = assert!(MAX_OPEN_FILES <= (u16::MAX >> 1) as usize);
const _: () = assert!(core::mem::size_of::<Option<Fd>>() == 2);

impl Fd {
    fn new(slot: usize, cloexec: bool) -> Self {
        let bits = ((slot as u16 + 1) << 1) | u16::from(cloexec);
        Self(NonZeroU16::new(bits).expect("one-based open-file slot"))
    }

    fn slot(self) -> usize {
        usize::from(self.0.get() >> 1) - 1
    }

    fn cloexec(self) -> bool {
        self.0.get() & 1 != 0
    }
}

/// The resolved executable dentry, independent of argv, cwd and descriptors.
#[derive(Clone, Copy)]
pub(crate) struct ExecIdentity {
    mount: u32,
    fs_id: u32,
    inode: u32,
    entry: Option<ram::Entry>,
    parent: u32,
    name: [u8; 255],
    len: u8,
}

impl ExecIdentity {
    #[cfg(any(feature = "ltp-target-timeout", target_arch = "loongarch64"))]
    pub(crate) fn image_key(&self) -> u64 {
        u64::from(self.fs_id) << 32 | u64::from(self.inode)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileObjectId {
    fs_id: u32,
    inode: u32,
}

const EPROC_STALE: isize = -4095;
const FD_WORDS: usize = MAX_FDS / 64;
const _: () = assert!(FD_WORDS * 64 == MAX_FDS);

/// 文件描述符按进程表编号。低位直接存放，高位按块分配。
/// `used` 决定哪些编号被占用，`regular` 只记录已确认的普通文件。
/// 同一个编号可被重新分配，查找提示不能代替占用检查。
struct FdTable {
    // Lazily verified regular files, keyed by descriptor in this table.
    // regular_seek and O_PATH are stable for a published open file.
    // No readiness or descriptor cache survives a slot replacement.
    regular: [core::cell::Cell<u64>; FD_WORDS],
    used: [u64; FD_WORDS],
    inline: [Option<Fd>; INLINE_FDS],
    high: [Option<alloc::boxed::Box<[Option<Fd>; FD_CHUNK_SIZE]>>; HIGH_FD_CHUNKS],
}

impl FdTable {
    const EMPTY: Self = Self {
        regular: [const { core::cell::Cell::new(0) }; FD_WORDS],
        used: [0; FD_WORDS],
        inline: [None; INLINE_FDS],
        high: [const { None }; HIGH_FD_CHUNKS],
    };

    fn reset(&mut self) {
        self.regular.fill(core::cell::Cell::new(0));
        self.used.fill(0);
        self.inline.fill(None);
        self.high.fill(None);
    }

    fn try_alloc_chunk() -> Result<alloc::boxed::Box<[Option<Fd>; FD_CHUNK_SIZE]>> {
        let mut entries = alloc::vec::Vec::new();
        entries
            .try_reserve_exact(FD_CHUNK_SIZE)
            .map_err(|_| ENOMEM)?;
        entries.resize(FD_CHUNK_SIZE, None);
        Ok(entries
            .into_boxed_slice()
            .try_into()
            .ok()
            .expect("exact fd chunk length"))
    }

    pub(super) fn get(&self, fd: usize) -> Option<Fd> {
        if fd < INLINE_FDS {
            self.inline[fd]
        } else if fd < MAX_FDS {
            let offset = fd - INLINE_FDS;
            self.high[offset / FD_CHUNK_SIZE]
                .as_deref()
                .and_then(|chunk| chunk[offset % FD_CHUNK_SIZE])
        } else {
            None
        }
    }

    fn ensure_slot(&mut self, fd: usize) -> Result<()> {
        if fd >= MAX_FDS {
            return Err(EBADF);
        }
        if fd >= INLINE_FDS {
            let chunk_index = (fd - INLINE_FDS) / FD_CHUNK_SIZE;
            if self.high[chunk_index].is_none() {
                self.high[chunk_index] = Some(Self::try_alloc_chunk()?);
            }
        }
        Ok(())
    }

    // 重新安装时先清掉旧编号的普通文件提示。即使新旧 fd 相等，
    // 新对象也可能是管道或设备，不能沿用上一次的类型判断。
    fn set_reserved(&mut self, fd: usize, value: Fd) {
        *self.regular[fd >> 6].get_mut() &= !(1u64 << (fd & 63));
        self.used[fd >> 6] |= 1u64 << (fd & 63);
        if fd < INLINE_FDS {
            self.inline[fd] = Some(value);
        } else {
            let offset = fd - INLINE_FDS;
            let chunk = self.high[offset / FD_CHUNK_SIZE]
                .as_deref_mut()
                .expect("reserved high fd chunk");
            chunk[offset % FD_CHUNK_SIZE] = Some(value);
        }
    }

    fn clear(&mut self, fd: usize, reclaim_empty: bool) -> Option<Fd> {
        if fd >= MAX_FDS {
            return None;
        }
        *self.regular[fd >> 6].get_mut() &= !(1u64 << (fd & 63));
        self.used[fd >> 6] &= !(1u64 << (fd & 63));
        if fd < INLINE_FDS {
            self.inline[fd].take()
        } else {
            let offset = fd - INLINE_FDS;
            let chunk_index = offset / FD_CHUNK_SIZE;
            let taken = self.high[chunk_index]
                .as_deref_mut()
                .and_then(|chunk| chunk[offset % FD_CHUNK_SIZE].take());
            if reclaim_empty && taken.is_some() && self.used[1 + chunk_index] == 0 {
                self.high[chunk_index] = None;
            }
            taken
        }
    }

    fn next_free(&self, minimum: usize, limit: usize) -> Result<usize> {
        let limit = limit.min(MAX_FDS);
        if minimum >= limit {
            return Err(EMFILE);
        }
        let mut word_idx = minimum >> 6;
        let last_word = (limit - 1) >> 6;
        let mut bit = minimum & 63;
        while word_idx <= last_word {
            let free_bits = !self.used[word_idx] & (!0u64 << bit);
            if free_bits != 0 {
                let fd = (word_idx << 6) + free_bits.trailing_zeros() as usize;
                return if fd < limit { Ok(fd) } else { Err(EMFILE) };
            }
            word_idx += 1;
            bit = 0;
        }
        Err(EMFILE)
    }

    pub(super) fn next_open_from(&self, start: usize) -> Option<(usize, Fd)> {
        if start >= MAX_FDS {
            return None;
        }
        let mut word_idx = start >> 6;
        let mut bit = start & 63;
        while word_idx < FD_WORDS {
            let live_bits = self.used[word_idx] & (!0u64 << bit);
            if live_bits != 0 {
                let fd = (word_idx << 6) + live_bits.trailing_zeros() as usize;
                return self.get(fd).map(|entry| (fd, entry));
            }
            word_idx += 1;
            bit = 0;
        }
        None
    }

    fn for_each_open(&self, mut f: impl FnMut(usize, Fd)) {
        for (word_idx, &word) in self.used.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                let fd = (word_idx << 6) + bit;
                if let Some(entry) = self.get(fd) {
                    f(fd, entry);
                }
                bits &= bits - 1;
            }
        }
    }

    fn set_cloexec_range(&mut self, start: usize, end: usize) {
        let end = end.min(MAX_FDS - 1);
        if start > end {
            return;
        }
        let first_word = start >> 6;
        let last_word = end >> 6;
        for word_idx in first_word..=last_word {
            let lo = if word_idx == first_word {
                start & 63
            } else {
                0
            };
            let hi = if word_idx == last_word { end & 63 } else { 63 };
            let mask = (!0u64 >> (63 - (hi - lo))) << lo;
            let mut bits = self.used[word_idx] & mask;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                let fd = (word_idx << 6) + bit;
                if fd < INLINE_FDS {
                    if let Some(entry) = self.inline[fd].as_mut() {
                        *entry = Fd::new(entry.slot(), true);
                    }
                } else {
                    let offset = fd - INLINE_FDS;
                    if let Some(entry) = self.high[offset / FD_CHUNK_SIZE]
                        .as_deref_mut()
                        .and_then(|chunk| chunk[offset % FD_CHUNK_SIZE].as_mut())
                    {
                        *entry = Fd::new(entry.slot(), true);
                    }
                }
                bits &= bits - 1;
            }
        }
    }

    /// 复制表项和已分配的高位块。表项中的 slot 仍指向原打开描述，
    /// 因此复制描述符表不会为每个 fd 创建独立的文件偏移。
    fn try_clone(&self) -> Result<Self> {
        let mut high = [const { None }; HIGH_FD_CHUNKS];
        for (dst, src) in high.iter_mut().zip(self.high.iter()) {
            if let Some(chunk) = src.as_deref() {
                let mut cloned = Self::try_alloc_chunk()?;
                cloned.copy_from_slice(chunk);
                *dst = Some(cloned);
            }
        }
        Ok(Self {
            regular: [const { core::cell::Cell::new(0) }; FD_WORDS],
            used: self.used,
            inline: self.inline,
            high,
        })
    }

    #[cfg(test)]
    fn allocated_high_chunks(&self) -> usize {
        self.high.iter().filter(|chunk| chunk.is_some()).count()
    }
}

#[derive(Clone, Copy)]
struct ProcessFiles {
    #[cfg(any(test, feature = "ltp-job-groups"))]
    scratch: job_tmp::Scratch,
    pid: usize,
    net: usize,
    fs: usize,
    resident: Option<(usize, usize)>,
    cgroup_ns: [u32; cgroup::SLOTS],
    mnt_ns: u32,
}

impl ProcessFiles {
    const EMPTY: Self = Self {
        #[cfg(any(test, feature = "ltp-job-groups"))]
        scratch: job_tmp::Scratch::Inactive,
        pid: 0,
        net: 0,
        fs: 0,
        resident: None,
        cgroup_ns: [0; cgroup::SLOTS],
        mnt_ns: 0,
    };
}

// Process identity and file tables are independent of CLONE_FS. One user
// per process (held until its final teardown), plus one per live worker.
#[derive(Clone, Copy)]
struct FsPaths {
    users: usize,
    cwd: PathRef,
    root: PathRef,
    umask: u16,
}

impl FsPaths {
    const EMPTY: Self = Self {
        users: 0,
        cwd: ROOT_PATH,
        root: ROOT_PATH,
        umask: 0o022,
    };
}

/// An open UNIX endpoint survives dup and fork. Both fd and file slots can
/// be recycled while the caller sleeps, so neither is an identity by itself.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct UnixWait {
    endpoint: unix::BoundUnix,
    rights_table: Option<(usize, u64)>,
}

/// A local wait observes changes to pipe endpoints and to the calling
/// process's descriptor numbers (including replacement via dup3).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LocalFdWait {
    table: usize,
    closed: u64,
    pipes: u64,
    poll: Option<(i32, u16)>,
    // An anonymous read endpoint pins its queue until the fd closes.
    // Check the table epoch before using this hint, including after dup3.
    pipe_reader: Option<u16>,
}

impl LocalFdWait {
    /// A wake only hints at readable data. Never reuse a read after the table,
    /// close epoch or anonymous endpoint has changed, including dup3 and fork.
    #[cfg(any(test, target_arch = "riscv64"))]
    pub(crate) fn same_pipe_reader(&self, files: &FileState, fd: usize) -> bool {
        self.pipe_reader.is_some()
            && files.local_io_wait(63, fd).is_some_and(|now| {
                self.table == now.table
                    && self.closed == now.closed
                    && self.poll == now.poll
                    && self.pipe_reader == now.pipe_reader
            })
    }

    /// A private table cannot be closed or shared while its sole owner
    /// sleeps. Only single-fd local polls rely on poll_generation alone.
    #[cfg(target_arch = "loongarch64")]
    pub(crate) fn independent_poll(&self, files: &FileState) -> bool {
        self.poll.is_some() && files.tables[self.table].users == 1
    }

    #[cfg(any(test, target_arch = "loongarch64"))]
    pub(crate) fn reader_queue(&self) -> Option<u16> {
        self.pipe_reader
    }

    /// Resolve both tables and compare queues, not fd numbers. Peers
    /// sharing the watched pipe, including dup/fork aliases, need a wake.
    #[cfg(any(test, target_arch = "loongarch64"))]
    pub(crate) fn unrelated_pipe(&self, files: &FileState, fd: usize) -> bool {
        let Some((watched, _)) = self.poll else {
            return false;
        };
        let queue = |table, fd| {
            let slot = files.fd_in(table, fd).ok()?.slot();
            match files.files[slot]?.object {
                Object::PipeRead(q) | Object::PipeWrite(q) => Some(q),
                _ => None,
            }
        };
        self.closed == files.tables[self.table].closed
            && files.tables[self.table].users == 1
            && matches!((queue(self.table, watched as usize), queue(files.table_id(), fd)),
                (Some(a), Some(b)) if a != b)
    }

    pub(crate) fn changed(&mut self, files: &FileState) -> bool {
        if self.closed != files.tables[self.table].closed {
            return true;
        }
        let generation = if self.poll.is_some() {
            files.pipes.poll_generation
        } else {
            files.pipe_generation()
        };
        if self.pipes == generation {
            return false;
        }
        self.pipes = generation;
        if let Some(q) = self.pipe_reader {
            let (readable, hup) = files.pipes.events(usize::from(q), true);
            return readable | hup != 0;
        }
        self.poll.is_none_or(|(fd, requested)| {
            fd >= 0
                && files
                    .fd_events_in(self.table, fd as usize, &mut false)
                    .is_ok_and(|(ready, always, _)| ((requested & ready) | always) != 0)
        })
    }
}

#[derive(Clone, Copy, Eq)]
struct OpenName {
    parent: u32,
    name: [u8; 255],
    len: u8,
}

// Scoped to one non-scheduling open. Reuse the checked parent and the
// negative lookup only for a plain final RAM name, never across syscalls.
struct OpenLookup {
    name: OpenName,
    missing: Option<(Located, usize)>,
}

impl OpenLookup {
    const EMPTY: Self = Self {
        name: OpenName::EMPTY,
        missing: None,
    };
}

// A reused slot can retain bytes beyond len. Compare only the live path.
impl PartialEq for OpenName {
    // 缓冲区可重复使用，名称末尾以 len 为界。比较整个数组会把上一次
    // 更长的文件名残留也算进路径，破坏同一父目录内的命中条件。
    fn eq(&self, other: &Self) -> bool {
        self.parent == other.parent
            && self.len == other.len
            && self.name[..usize::from(self.len)] == other.name[..usize::from(other.len)]
    }
}

impl OpenName {
    const EMPTY: Self = Self {
        parent: 0,
        name: [0; 255],
        len: 0,
    };

    fn from_parts(parent: u32, name: &[u8]) -> Self {
        let mut entry = Self::EMPTY;
        if name.len() <= entry.name.len() {
            entry.set_parts(parent, name);
        }
        entry
    }

    fn set_parts(&mut self, parent: u32, name: &[u8]) {
        self.name[..name.len()].copy_from_slice(name);
        self.parent = parent;
        self.len = name.len() as u8;
    }
}

#[derive(Clone, Copy)]
enum MagicTarget {
    Node(usize),
    NonNode(Object),
}

pub(crate) struct FileState {
    // The caller, not the owner of a shared descriptor table.
    pub(crate) credentials: Credentials,
    workspace: Option<&'static str>,
    processes: [ProcessFiles; MAX_FILE_TABLES],
    networks: [procfs::NetConfig; MAX_FILE_TABLES],
    paths: [FsPaths; fd_table::TASKS],
    fs_index: usize,
    tasks: [fd_table::TaskFiles; fd_table::TASKS],
    tables: [fd_table::SharedTable; fd_table::TASKS],
    current: usize,
    slot_generations: [u8; MAX_FILE_TABLES],
    active: usize,
    files: [Option<OpenFile>; MAX_OPEN_FILES],
    first_free_file: usize,
    // Exclusive upper bounds, independent of holes below them. The last
    // reference can belong to a fork or a descriptor in transit.
    open_end: usize,
    task_end: usize,
    // Exclusive bounds are independent: a leader may exit before its workers.
    process_end: usize,
    open_names: [OpenName; MAX_OPEN_FILES],
    proc_fresh: bool,
    needs_proc_retry: bool,
    ram: &'static RamStorage,
    file_truncation: Option<(u64, usize)>,
    vm_memory: Option<fn() -> memory::MemoryPages>,
    blocks: blocks::Blocks,
    loops: loopdev::LoopDevices,
    ramdisk: RefCell<ramdisk::RamDisks>,
    modules_parent: Option<u32>,
    rtc: Option<rtc::Rtc>,
    runtimes: [Option<runtime::RuntimeFile>; runtime::SLOTS],
    mount: RefCell<fat::Mount>,
    ext2_mount: RefCell<ext2::Mount>,
    next_mount_id: u32,
    next_peer_group: u32,
    next_mnt_ns: u32,
    instances: alloc::vec::Vec<mount::Instance>,
    covered_bloom: u64,
    extra_mounts: bool,
    tmpfs: alloc::vec::Vec<mount::Tmpfs>,
    overlay: RefCell<overlay::OverlayState>,
    pipes: Pipes,
    unix: unix::Sockets,
    contexts: alloc::vec::Vec<fs_context::FsContext>,
    eventfds: eventfd::EventFds,
    epolls: RefCell<epoll::Epolls>,
    semaphores: sysv_sem::Namespace,
    timerfds: timerfd::TimerFds,
    inotifies: inotify::Inotifies,
    fanotifies: fanotify::Fanotifies,
    dnotifies: dnotify::Dnotifies,
    fifo_opens: alloc::vec::Vec<fifo::PendingOpen>,
    record_locks: record_lock::RecordLocks,
    leases: lease::Leases,
    fsize_exceeded: bool,
    proc: procfs::Processes,
    cgroups: cgroup::State,
    mapping_refs: alloc::vec::Vec<mapping::MappingRef>,
    next_mapping_key: u64,
    proc_maps: Option<(u32, Result<maps::ProcMaps>)>,
    directory_index: RefCell<DirIndex>,
    io_scratch: RefCell<[u8; IO_BYTES]>,
}

impl FileState {
    pub(crate) const fn new(ram: &'static RamStorage) -> Self {
        Self {
            credentials: Credentials::ROOT,
            processes: [ProcessFiles::EMPTY; MAX_FILE_TABLES],
            networks: [procfs::NetConfig::EMPTY; MAX_FILE_TABLES],
            paths: [FsPaths::EMPTY; fd_table::TASKS],
            fs_index: 0,
            tasks: [fd_table::TaskFiles::EMPTY; fd_table::TASKS],
            tables: [const { fd_table::SharedTable::EMPTY }; fd_table::TASKS],
            current: 0,
            slot_generations: [0; MAX_FILE_TABLES],
            active: 0,
            workspace: None,
            files: [None; MAX_OPEN_FILES],
            first_free_file: 0,
            open_end: 0,
            task_end: 0,
            process_end: 0,
            open_names: [OpenName::EMPTY; MAX_OPEN_FILES],
            proc_fresh: true,
            needs_proc_retry: false,
            ram,
            file_truncation: None,
            vm_memory: None,
            blocks: blocks::Blocks::new(),
            loops: loopdev::LoopDevices::new(),
            ramdisk: RefCell::new(ramdisk::RamDisks::new()),
            modules_parent: None,
            rtc: None,
            runtimes: [None; runtime::SLOTS],
            mount: RefCell::new(fat::Mount::empty()),
            ext2_mount: RefCell::new(ext2::Mount::EMPTY),
            next_mount_id: 1028,
            next_peer_group: 1,
            next_mnt_ns: 1,
            instances: alloc::vec::Vec::new(),
            covered_bloom: 0,
            extra_mounts: false,
            tmpfs: alloc::vec::Vec::new(),
            overlay: RefCell::new(overlay::OverlayState::new()),
            pipes: Pipes::new(),
            unix: unix::Sockets::new(),
            contexts: alloc::vec::Vec::new(),
            eventfds: eventfd::EventFds::new(),
            epolls: RefCell::new(epoll::Epolls::new()),
            semaphores: sysv_sem::Namespace::new(),
            timerfds: timerfd::TimerFds::new(),
            inotifies: inotify::Inotifies::new(),
            fanotifies: fanotify::Fanotifies::new(),
            dnotifies: dnotify::Dnotifies::new(),
            fifo_opens: alloc::vec::Vec::new(),
            record_locks: record_lock::RecordLocks::new(),
            leases: lease::Leases::new(),
            fsize_exceeded: false,
            proc: procfs::Processes::EMPTY,
            cgroups: cgroup::State::new(),
            mapping_refs: alloc::vec::Vec::new(),
            next_mapping_key: 1,
            proc_maps: None,
            directory_index: RefCell::new(DirIndex::new()),
            io_scratch: RefCell::new([0; IO_BYTES]),
        }
    }

    /// The architecture supplies the user VM pool. Only publish memory totals
    /// when both that pool and the file-page pool can be accounted for.
    pub(crate) const fn with_vm_memory(mut self, provider: fn() -> memory::MemoryPages) -> Self {
        self.vm_memory = Some(provider);
        self
    }

    fn block_media(&self, dev: Option<u32>) -> Result<blocks::FatMedia<'_>> {
        let dev = dev.ok_or(ENXIO)?;
        if loopdev::is_loop(dev) {
            Ok(blocks::FatMedia::Loop(self.loops.disk(dev, self.ram)?))
        } else if ramdisk::is_device(dev) {
            Ok(blocks::FatMedia::RamDisk(
                ramdisk::RamDiskMedia::new(self.ramdisk.borrow_mut(), dev).ok_or(ENXIO)?,
            ))
        } else {
            Ok(blocks::FatMedia::Block(self.blocks.media_for(Some(dev))?))
        }
    }

    fn fat_media(&self) -> Result<blocks::FatMedia<'_>> {
        self.block_media(self.blocks.mounted)
    }

    fn ext2_media(&self) -> Result<blocks::FatMedia<'_>> {
        self.block_media(self.blocks.ext2_mounted)
    }

    pub(crate) fn memory(&self) -> memory::MemoryPages {
        let files = self.ram.borrow().memory();
        match self.vm_memory {
            Some(provider) => files.plus(provider()),
            None => files,
        }
    }

    pub(super) fn logical_fallocate_budget(&self) -> usize {
        if self.vm_memory.is_some() {
            // Standard tmpfs 50% of 1 GiB guest RAM for sparse zero-backed fallocate
            // (resident non-zero pages remain bounded by PagePool).
            (512 << 20) / ram::BLOCK
        } else {
            0
        }
    }

    pub(crate) fn supports<R: ReadAt>(fs: &Ext4<'_, R>) -> bool {
        fs.inode_limit() < ext2::FIRST
    }

    /// Give RV Linux programs the POSIX shared-memory directory expected by
    /// libc. Objects use ordinary RAM inodes, fds and shared file mappings.
    #[cfg(any(target_arch = "riscv64", test))]
    pub(crate) fn start_rv_case<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        cwd: u32,
        workspace: Option<&'static str>,
        read_time: fn() -> Option<[u8; 36]>,
        lp64d: Option<&'static [u8]>,
        unwind: Option<&'static [u8]>,
    ) -> core::result::Result<(), ext4::Error> {
        if workspace.is_some() && workspace == self.workspace {
            return self.start_case(fs, cwd, workspace);
        }
        // Resolve lower entries before changing the namespace. Keep an existing
        // /dev (including a symlink), and install devices alongside /dev/shm.
        use ext4::Error::NotFound;
        enum DevDir {
            Create,
            Existing { inode: u32, need_shm: bool },
            Unavailable,
        }
        let plan = match fs.child(ext4::ROOT, b"dev") {
            Err(NotFound) => DevDir::Create,
            Err(error) => return Err(error),
            Ok(_) => match fs.resolve(ext4::ROOT, "/dev", true) {
                Ok(dev) if dev.is_directory() => {
                    let need_shm = match fs.child(dev.inode, b"shm") {
                        Ok(_) => false,
                        Err(NotFound) => true,
                        Err(error) => return Err(error),
                    };
                    DevDir::Existing {
                        inode: dev.inode,
                        need_shm,
                    }
                }
                Ok(_) | Err(NotFound) => DevDir::Unavailable,
                Err(error) => return Err(error),
            },
        };
        self.start_case(fs, cwd, workspace)?;
        self.install_split_musl(fs, 243, lp64d)?;
        self.install_split_rv_glibc(fs, unwind)?;
        let (dev, need_shm) = match plan {
            DevDir::Create => (
                self.ram
                    .borrow_mut()
                    .add(ext4::ROOT, b"dev", 0o040755, None)
                    .expect("free directory slot in fresh workspace"),
                true,
            ),
            DevDir::Existing { inode, need_shm } => (inode, need_shm),
            DevDir::Unavailable => {
                self.rtc = None;
                return Ok(());
            }
        };
        if need_shm {
            self.ram
                .borrow_mut()
                .add(dev, b"shm", 0o041777, None)
                .expect("free directory slot in fresh workspace");
        }
        self.rtc = Some(rtc::Rtc {
            directory: dev,
            read_time,
            entropy: None,
        });
        self.refresh_modules_parent(fs);
        Ok(())
    }

    fn refresh_modules_parent<R: ReadAt>(&mut self, fs: &mut Ext4<'_, R>) {
        self.modules_parent = None;
        self.modules_parent = Some(
            self.resolve(fs, ROOT_PATH, "/lib", true)
                .ok()
                .filter(|node| node.is_directory() && !procfs::is_proc(node.inode))
                .map_or(procfs::LIB_DIR, |node| node.inode),
        );
    }

    fn seed_config<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        directory: &[u8],
        mode: u16,
        files: &[(&[u8], &[u8])],
    ) -> core::result::Result<(), ext4::Error> {
        use ext4::Error;
        if files.is_empty() {
            return Ok(());
        }
        let mut ram = self.ram.borrow_mut();
        let parent = match fs.child(ext4::ROOT, directory) {
            Ok(dir) if dir.is_directory() => dir.inode,
            // A disk may manage /boot itself. Never follow a symlink or
            // reject the workspace just because it has no boot directory.
            Ok(_) if directory == b"boot" => return Ok(()),
            Ok(dir) if dir.is_symlink() => return Err(Error::SymlinkLoop),
            Ok(_) => return Err(Error::NotDirectory),
            Err(Error::NotFound) => ram
                .add(ext4::ROOT, directory, 0o040755, None)
                .map_err(|_| Error::Io)?,
            Err(error) => return Err(error),
        };
        for &(name, data) in files {
            if name.is_empty()
                || name.len() > 255
                || matches!(name, b"." | b"..")
                || name.contains(&b'/')
                || name.contains(&0)
            {
                return Err(Error::InvalidPath);
            }
            if ram.child(parent, name).is_some() {
                continue;
            }
            if parent < FIRST_INODE {
                match fs.child(parent, name) {
                    // Preserve even dangling symlinks. Never write through them.
                    Ok(_) => continue,
                    Err(Error::NotFound) => (),
                    Err(error) => return Err(error),
                }
            }
            let inode = ram.add(parent, name, mode, None).map_err(|_| Error::Io)?;
            if ram.write(inode, 0, data).map_err(|_| Error::Io)? != data.len() {
                return Err(Error::Io);
            }
        }
        Ok(())
    }

    pub(crate) fn start_case<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        cwd: u32,
        workspace: Option<&'static str>,
    ) -> core::result::Result<(), ext4::Error> {
        self.start_with_config(fs, cwd, workspace, accounts::ETC_FILES)
    }

    // Each item names one public file directly under /etc. Only a fresh
    // workspace is seeded, before any task or mount can observe its contents.
    pub(crate) fn start_with_config<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        cwd: u32,
        workspace: Option<&'static str>,
        files: &[(&[u8], &[u8])],
    ) -> core::result::Result<(), ext4::Error> {
        // Suite transitions happen after VM teardown. Never recycle backing
        // pages while the previous address space still owns a file reference.
        if !self.mapping_refs.is_empty() {
            return Err(ext4::Error::Io);
        }
        self.credentials = Credentials::ROOT;
        if self.blocks.mounted.is_some() {
            self.mount
                .borrow()
                .flush(&mut self.fat_media().map_err(|_| ext4::Error::Io)?)
                .map_err(|_| ext4::Error::Io)?;
            self.blocks.mounted = None;
        }
        if self.blocks.ext2_mounted.is_some() {
            if let Ok(mut disk) = self.ext2_media() {
                let _ = self.ext2_mount.borrow().sync(&mut disk, None);
            }
            self.blocks.ext2_mounted = None;
        }
        self.directory_index.get_mut().invalidate();
        if workspace.is_some() && workspace == self.workspace {
            // Keep directory entries and file contents, but start the new case
            // with fresh task tables and release any remaining fd references.
            for slot in 0..MAX_FILE_TABLES {
                if self.processes[slot].pid != 0 {
                    self.active = slot;
                    self.close_active_process();
                }
            }
        } else {
            // Keep any image-supplied /tmp entry and its contents. Only a
            // genuinely absent entry is supplied by the volatile workspace.
            let need_tmp = match fs.child(ext4::ROOT, b"tmp") {
                Ok(_) => false,
                Err(ext4::Error::NotFound) => true,
                Err(error) => return Err(error),
            };
            // An overlay on a RAM directory belongs to this workspace. Its
            // inode number can be reused for an unrelated file after reset.
            if self
                .rtc
                .is_some_and(|devices| devices.directory >= FIRST_INODE)
            {
                self.rtc = None;
            }
            self.workspace = None;
            self.blocks = blocks::Blocks::new();
            self.blocks.discover();
            self.blocks.root = blocks::FIRST + u32::from(fs.is_partitioned());
            self.unix = unix::Sockets::new();
            self.pipes.reset(&mut self.ram.borrow_mut());
            self.loops.reset();
            self.ramdisk.get_mut().reset();
            self.ram.borrow_mut().reset();
            self.runtimes = [None; runtime::SLOTS];
            #[cfg(target_arch = "loongarch64")]
            {
                #[cfg(feature = "la-glibc-runtime")]
                let unwind: Option<&'static [u8]> =
                    Some(include_bytes!(concat!(env!("OUT_DIR"), "/libgcc_s.so.1")));
                #[cfg(not(feature = "la-glibc-runtime"))]
                let unwind = None;
                let musl =
                    include_bytes!(concat!(env!("OUT_DIR"), "/ld-musl-loongarch-lp64d.so.1"));
                self.install_la_runtimes(fs, musl, unwind)?;
                // POSIX shared-memory objects use ordinary files and mappings
                // in the volatile /dev/shm directory of this workspace.
                if let Some(dev) = self.rtc.map(|rtc| rtc.directory) {
                    let missing = if dev == rtc::DEV {
                        true
                    } else {
                        match fs.child(dev, b"shm") {
                            Ok(_) => false,
                            Err(ext4::Error::NotFound) => true,
                            Err(error) => return Err(error),
                        }
                    };
                    if missing {
                        self.ram
                            .borrow_mut()
                            .add(dev, b"shm", 0o041777, None)
                            .map_err(|_| ext4::Error::Io)?;
                    }
                }
            }
            if need_tmp {
                self.ram
                    .borrow_mut()
                    .add(ext4::ROOT, b"tmp", 0o041777, None)
                    .map_err(|_| ext4::Error::Io)?;
            }
            // Public ABI features provided by both 64-bit disk kernels.
            // Keep this partial list independent of the programs on disk.
            // A pre-existing boot config takes precedence.
            // Keep both the seeded and the virtual boot paths consistent.
            let boot: &[(&[u8], &[u8])] = if files.is_empty() {
                &[]
            } else {
                &[(
                    crate::linux_process_abi::CURRENT_BOOT_CONFIG,
                    procfs::KERNEL_CONFIG_TEXT,
                )]
            };
            if let Err(error) = self
                .seed_config(fs, b"etc", 0o100644, files)
                .and_then(|_| self.seed_config(fs, b"boot", 0o100444, boot))
            {
                self.loops.reset();
                self.ram.borrow_mut().reset();
                return Err(error);
            }
            self.refresh_modules_parent(fs);
        }
        if workspace.is_some() && workspace == self.workspace {
            self.unix = unix::Sockets::new();
            self.pipes.reset(&mut self.ram.borrow_mut());
            self.overlay_cleanup_work_dirs();
            for mount in &self.tmpfs {
                self.ram.borrow_mut().remove_mount(mount.root);
            }
        }
        self.workspace = workspace;
        self.mount.get_mut().clear();
        self.ext2_mount.get_mut().reset();
        self.cgroups = cgroup::State::new();
        self.tmpfs.clear();
        self.init_mount_table();
        self.overlay.get_mut().reset();
        self.contexts.clear();
        self.eventfds.reset();
        self.epolls.get_mut().reset();
        self.semaphores = sysv_sem::Namespace::new();
        self.timerfds.reset();
        self.inotifies.reset();
        self.fanotifies.reset();
        self.dnotifies.reset();
        self.fifo_opens.clear();
        self.record_locks = record_lock::RecordLocks::new();
        self.leases.reset();
        self.proc.reset();
        self.networks.fill(procfs::NetConfig::EMPTY);
        self.proc_maps = None;
        self.processes.fill(ProcessFiles::EMPTY);
        self.init_tables();
        self.slot_generations[0] =
            ((u32::from(self.slot_generations[0]) + 1) % procfs::FD_GENERATIONS) as u8;
        self.active = 0;
        self.processes[0].pid = UNBOUND_PID;
        self.processes[0].mnt_ns = 1;
        self.paths.fill(FsPaths::EMPTY);
        self.fs_index = 0;
        self.paths[0].users = 1;
        self.paths[0].cwd = PathRef {
            inode: cwd,
            mount: 1,
        };
        // Case boundaries discard all fd tables, including inherited sockets.
        #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
        crate::ipv4::reset();
        self.files.fill(None);
        self.first_free_file = 0;
        self.open_end = 0;
        self.proc_fresh = true;
        self.needs_proc_retry = false;
        self.open_names.fill(OpenName::EMPTY);
        for (fd, object) in [Object::Stdin, Object::Console, Object::Console]
            .into_iter()
            .enumerate()
        {
            self.install(fd, object, usize::from(fd != 0));
        }
        Ok(())
    }

    /// 按退出者的 PID 选择待清理的表。代收子进程时，当前活动表
    /// 可能仍属于父进程，不能直接关闭当前表的文件。
    pub(crate) fn exit_process(&mut self, pid: usize) {
        if pid == 0 {
            return;
        }
        let Some(slot) = self.processes.iter().position(|p| p.pid == pid) else {
            return;
        };
        self.active = slot;
        self.close_active_process();
    }

    fn release_paths(&mut self, slot: usize) {
        self.paths[slot].users -= 1;
        if self.paths[slot].users == 0 {
            let FsPaths { cwd, root, .. } = self.paths[slot];
            self.paths[slot] = FsPaths::EMPTY;
            self.collect(cwd.inode);
            self.collect(root.inode);
            self.release_detached(cwd.mount);
            self.release_detached(root.mount);
        }
    }

    fn close_active_process(&mut self) {
        let pid = self.processes[self.active].pid;
        self.cancel_fifo_process(pid);
        self.record_locks.discard_waiters(pid);
        self.release_process_tables();
        let paths = self.processes[self.active].fs;
        let mnt_ns = self.processes[self.active].mnt_ns;
        #[cfg(any(test, feature = "ltp-job-groups"))]
        let scratch = self.processes[self.active].scratch;
        self.processes[self.active] = ProcessFiles::EMPTY;
        while self.process_end > 0 && self.processes[self.process_end - 1].pid == 0 {
            self.process_end -= 1;
        }
        self.slot_generations[self.active] =
            ((u32::from(self.slot_generations[self.active]) + 1) % procfs::FD_GENERATIONS) as u8;
        for exe in self.proc.drop_executable(self.active) {
            self.collect_dentry(exe.entry, exe.inode);
            self.release_detached(exe.mount);
        }
        self.release_paths(paths);
        self.release_mount_ns(mnt_ns);
        #[cfg(any(test, feature = "ltp-job-groups"))]
        self.finish_scratch(scratch);
    }

    /// Resolve against this process's cwd and read the complete image without
    /// allocating a descriptor or changing any open file's offset.
    #[cfg(test)]
    pub(crate) fn read_exec<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        path: &str,
        output: &mut [u8],
    ) -> Result<usize> {
        self.read_exec_cached(fs, path, output, &mut None)
    }

    /// A single loader can keep the prefix of its private staging buffer across
    /// execs within one mounted case. Always resolve the path and permissions.
    /// Only the read-only EXT4 volume has stable file bytes and inode numbers.
    #[cfg(test)]
    pub(crate) fn read_exec_cached<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        path: &str,
        output: &mut [u8],
        cached: &mut Option<(u32, usize)>,
    ) -> Result<usize> {
        let file = self.resolve(fs, self.paths[self.fs_index].cwd, path, true)?;
        if !file.is_file()
            || self.require(file.meta, Access::Filesystem, 1).is_err()
            || self.mount_flags(file.mount) & mount::MS_NOEXEC != 0
        {
            return Err(-13); // EACCES
        }
        self.check_exec_no_writers(file.inode)?;
        self.copy_exec(fs, file, output, cached)
    }

    fn copy_exec<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        file: Located,
        output: &mut [u8],
        cached: &mut Option<(u32, usize)>,
    ) -> Result<usize> {
        if file.size > output.len() as u64 {
            return Err(-27); // EFBIG: this suite's image buffer cannot hold the file.
        }
        let size = file.size as usize;
        // FileState::supports keeps synthetic and writable inodes above this
        // bound. Writable VFAT partitions cannot overlap the EXT4 volume.
        // Boot runtimes also have disjoint, immutable inodes. A dynamic
        // loader from kernel rodata can share its read-only text across
        // fork just like one resolved from the original EXT4 disk.
        let key = (file.inode <= fs.inode_limit() || self.runtime_file(file.inode).is_some())
            .then_some((file.inode, size));
        if key.is_some() && key == *cached {
            return Ok(size);
        }
        // A short or failed read may already have overwritten the old prefix.
        *cached = None;
        if self.read_node(fs, file.inode, 0, &mut output[..size])? != size {
            return Err(EIO);
        }
        *cached = key;
        Ok(size)
    }

    #[cfg(test)]
    pub(crate) fn close_on_exec(&mut self) {
        let prepared = self.prepare_exec_files().unwrap();
        self.commit_exec_files(prepared);
    }

    /// 先分离共享文件表，再处理本进程的 CLOEXEC 位。若先逐项关闭，
    /// 仍在使用旧表的任务会看到本应只发生在新映像中的变化。
    /// Only called after the new image and stack have been validated.
    pub(crate) fn commit_exec_files(&mut self, prepared: ExecFiles) {
        self.detach_prepared(prepared);
        let pid = self.processes[self.active].pid;
        self.cancel_fifo_process(pid);
        self.record_locks.discard_waiters(pid);
        let mut fd = 0;
        while let Some((open_fd, entry)) = self.table().entries.next_open_from(fd) {
            if entry.cloexec() {
                self.close(open_fd).expect("live close-on-exec descriptor");
            }
            fd = open_fd + 1;
        }
    }

    #[cfg(test)]
    pub(crate) fn reset<R: ReadAt>(&mut self, fs: &mut Ext4<'_, R>, cwd: u32) {
        self.start_case(fs, cwd, None).unwrap();
    }

    #[cfg(test)]
    pub(crate) fn mount_resources(&self) -> (usize, usize, usize) {
        (
            self.contexts.len(),
            self.instances.iter().filter(|m| m.id > 2).count(),
            self.tmpfs.len(),
        )
    }

    #[cfg(test)]
    pub(crate) fn active_high_fd_chunks(&self) -> usize {
        self.table().entries.allocated_high_chunks()
    }

    pub(crate) fn handles(id: usize) -> bool {
        matches!(
            id,
            5..=17
                | 19..=22
                | 23..=28
                | 29
                | 32..=40
                | 43..=57
                | 59
                | 61..=71
                | 73
                | 75..=77
                | 78..=87
                | 88
                | 97
                | 166
                | 190..=193
                | 198..=212
                | 213
                | 223
                | 242 | 243
                | 262..=265
                | 267..=270
                | 276
                | 279
                | 285..=287
                | 291
                | 428..=433
                | 436..=437
                | 439
                | 441..=442
                | 452
        )
    }

    #[cfg(test)]
    pub(crate) fn syscall<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        id: usize,
        args: [usize; 6],
    ) -> isize {
        self.syscall_may_block::<U, R>(fs, id, args, 0)
            .unwrap_or(ENOSYS)
    }

    /// The task table is copied on demand for calls that can inspect procfs.
    /// Arm lazy procfs snapshot checks for the next syscall_may_block call.
    #[cfg(any(test, target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) fn begin_lazy_proc(&mut self) {
        self.proc_fresh = false;
        self.needs_proc_retry = false;
    }

    /// Mark the procfs snapshot fresh before retrying a syscall that touched procfs.
    #[cfg(any(test, target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) fn mark_proc_fresh(&mut self) {
        self.proc_fresh = true;
        self.needs_proc_retry = false;
    }

    #[cfg(any(test, target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) fn take_needs_proc_retry(&mut self) -> bool {
        core::mem::replace(&mut self.needs_proc_retry, false)
    }

    pub(crate) fn local_fd_wait(&self) -> LocalFdWait {
        LocalFdWait {
            table: self.table_id(),
            closed: self.table().closed,
            pipes: self.pipe_generation(),
            poll: None,
            pipe_reader: None,
        }
    }

    pub(crate) fn local_poll_wait<U: User>(&self, ptr: usize) -> LocalFdWait {
        let mut wait = self.local_fd_wait();
        let mut pollfd = [0; 8];
        if U::load(ptr, &mut pollfd).is_ok() {
            wait.poll = Some((
                i32::from_le_bytes(pollfd[..4].try_into().unwrap()),
                u16::from_le_bytes(pollfd[4..6].try_into().unwrap()),
            ));
            wait.pipes = self.pipes.poll_generation;
        }
        wait
    }

    fn unix_endpoint(&self, call: usize, args: &[usize; 6]) -> Option<unix::BoundUnix> {
        let endpoint = |fd| match self.open_file(fd).ok()?.1.object {
            Object::UnixSocket(id) => Some(id),
            Object::UnixStream(stream) => Some(stream.local),
            _ => None,
        };
        match call {
            63..=66 | 202 | 203 | 206 | 207 | 211 | 212 | 242 | 243 | 269 => endpoint(args[0]),
            71 => endpoint(args[0] as u32 as usize),
            // A blocking splice has at most one socket; the other end is a pipe.
            76 => endpoint(args[0] as u32 as usize).or_else(|| endpoint(args[2] as u32 as usize)),
            _ => None,
        }
    }

    /// Capture immediately after blocking, before releasing the VFS. A retry
    /// parses SCM_RIGHTS again, so a close or dup3 must invalidate that lookup.
    pub(crate) fn unix_wait(&self, call: usize, args: &[usize; 6]) -> Option<UnixWait> {
        Some(UnixWait {
            endpoint: self.unix_endpoint(call, args)?,
            rights_table: (matches!(call, 211 | 269) && self.unix.sending_rights)
                .then(|| (self.table_id(), self.table().closed)),
        })
    }

    pub(crate) fn check_unix_wait(
        &self,
        wait: UnixWait,
        call: usize,
        args: &[usize; 6],
    ) -> Result<()> {
        if self.unix_endpoint(call, args) == Some(wait.endpoint)
            && wait
                .rights_table
                .is_none_or(|saved| saved == (self.table_id(), self.table().closed))
        {
            Ok(())
        } else {
            Err(EBADF)
        }
    }

    pub(crate) fn local_io_wait(&self, syscall: usize, fd: usize) -> Option<LocalFdWait> {
        if !matches!(syscall, 63..=66 | 206 | 207 | 211 | 212) {
            return None;
        }
        let file = self.files[self.fd(fd).ok()?.slot()].as_ref()?;
        let interest = match (syscall, file.object) {
            (63 | 65, Object::PipeRead(_)) | (63 | 65 | 207 | 212, Object::UnixStream(_)) => POLLIN,
            // Streams can send a prefix. Atomic pipe writes need a specific
            // byte count and must continue to observe every drain instead.
            (64 | 66 | 206 | 211, Object::UnixStream(_)) => POLLOUT,
            _ => return None,
        };
        let mut wait = self.local_fd_wait();
        wait.poll = Some((fd as i32, interest));
        if let Object::PipeRead(q) = file.object
            && file.flags & O_PATH == 0
        {
            wait.pipe_reader = u16::try_from(q).ok();
        }
        wait.pipes = self.pipes.poll_generation;
        Some(wait)
    }

    pub(crate) fn local_poll_generation(&self) -> (u64, Option<u16>) {
        let generation = self.pipes.poll_generation;
        let queue = self
            .pipes
            .last_transfer
            .and_then(|(seen, q)| (seen == generation).then_some(q));
        (generation, queue)
    }

    pub(crate) fn pipe_generation(&self) -> u64 {
        self.pipes.generation
    }

    /// 返回值属于系统调用层。`Some` 是可交还用户态的结果，包含负错误码。
    /// `None` 要求保留本次调用。先用 `take_needs_proc_retry` 判断是否需要
    /// 刷新进程快照并立即重试，其余阻塞请求才交给相应等待机制。
    /// 非阻塞调用的 EAGAIN 和向量传输的短计数都属于已完成的结果。
    /// 重试时沿用原始参数，不能从用户寄存器中取已经改写的返回值。
    pub(crate) fn syscall_may_block<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        id: usize,
        args: [usize; 6],
        tid: usize,
    ) -> Option<isize> {
        let [a, b, c, d, _, flags] = args;
        let result = match id {
            63..=66 | 200..=212 | 242 | 243 | 269 if self.is_local_call(id, a) => {
                self.local_call::<U, R>(fs, id, args)
            }
            25 if record_lock::is_record_lock(b as u32) => {
                self.record_lock::<U, R>(fs, a, b as u32, c, tid)
            }
            32 => self.flock(a, b as u32),
            265 => self.open_by_handle_at::<U, R>(fs, a, b, c),
            45 => self.truncate_path::<U, R>(fs, a, b as i64),
            56 => match self.retry_fifo_open::<U>(tid) {
                Some(result) => result,
                None => self.open::<U, R>(fs, a, b, c, d as u16, tid),
            },
            437 => match self.retry_fifo_open::<U>(tid) {
                Some(result) => result,
                None => self.openat2::<U, R>(fs, a, b, c, d, tid),
            },
            71 if self.open_file(a as u32 as usize).is_ok_and(|(_, out)| {
                matches!(out.object, Object::PipeWrite(_) | Object::Fifo(_))
            }) && self
                .open_file(b as u32 as usize)
                .is_ok_and(|(_, input)| matches!(input.object, Object::Node(_))) =>
            {
                self.splice::<U, R>(fs, [b, c, a, 0, d, 0])
            }
            71 if self.is_local_call(id, a) => match self.sendfile::<U, R>(fs, a, b, c, d) {
                Err(EAGAIN)
                    if self
                        .open_file(a)
                        .is_ok_and(|(_, file)| file.flags & O_NONBLOCK == 0) =>
                {
                    Err(IoError::WouldBlock)
                }
                other => other.map_err(IoError::from),
            },
            75 => self.vmsplice::<U>(args),
            76 => self.splice::<U, R>(fs, args),
            77 => self.tee(args),
            63 | 64 | 67 | 68 => {
                let write = id == 64 || id == 68;
                let off = (id >= 67).then_some(d as i64);
                #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
                let fast = if write {
                    self.try_ram_write_at::<U>(a, b, c, off, U::realtime)
                } else {
                    self.try_ram_read_at::<U>(a, b, c, off, U::realtime)
                };
                #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
                match fast {
                    Ok(Some(n)) => Ok(n),
                    Err(e) => Err(e.into()),
                    Ok(None) => self.io::<U, R>(fs, a, b, c, write, off),
                }
                #[cfg(not(any(target_arch = "riscv64", target_arch = "loongarch64", test)))]
                self.io::<U, R>(fs, a, b, c, write, off)
            }
            // On the native 64-bit Linux ABI, pos_l contains the full offset.
            65 | 66 | 69 | 70 => self.vector::<U, R>(
                fs,
                a,
                b,
                c,
                id == 66 || id == 70,
                (id >= 69).then_some(d as i64),
                0,
            ),
            // The native ABI carries the full offset in pos_l and flags in
            // argument six. Offset -1 selects the open description's cursor.
            286 | 287 => {
                let offset = d as i64;
                self.vector::<U, R>(
                    fs,
                    a,
                    b,
                    c,
                    id == 287,
                    (offset != -1).then_some(offset),
                    flags as u32,
                )
            }
            _ => self
                .ready_syscall::<U, R>(fs, id, args)
                .map_err(IoError::from),
        };
        self.proc_maps = None;
        // A short writev can finish at a vector boundary. Signal only if
        // this syscall actually failed due to the caller's soft limit.
        if core::mem::take(&mut self.fsize_exceeded) && matches!(result, Err(IoError::Errno(-27))) {
            self.leases.push_signal(lease::SignalTarget::Tid(tid), 25); // SIGXFSZ
        }
        self.proc_fresh = true;
        // 这里把内部重试原因与用户可见的 errno 分开。快照过期没有外部唤醒者，
        // 若只返回 WouldBlock 而不保留刷新标记，调用方可能一直等不到事件。
        let completed = match result {
            Ok(value) => Some(value as isize),
            Err(IoError::Errno(EPROC_STALE)) => {
                self.needs_proc_retry = true;
                None
            }
            Err(IoError::Errno(error)) => Some(error),
            Err(IoError::WouldBlock) => None,
        };
        // A retry may finish before fanotify_access (e.g. a shared fd
        // was closed). Never carry its decision into a new read on a dup.
        if completed.is_some() && matches!(id, 63 | 65 | 67 | 69 | 286) {
            self.cancel_fanotify_read(self.tasks[self.current].tid);
        }
        completed
    }

    fn ready_syscall<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        id: usize,
        args: [usize; 6],
    ) -> Result<usize> {
        let [a, b, c, d, e, _] = args;
        match id {
            5..=16 => self.xattr_syscall::<U, R>(fs, id, args),
            17 => self.getcwd::<U, R>(fs, a, b),
            19 => self.eventfd2::<U>(a as u32, b),
            20 => self.epoll_create1::<U>(a),
            21 => self.epoll_ctl::<U>(a, b, c, d),
            22 => self.epoll_wait_nonblock::<U>(a, b, c, d, false),
            441 => self.epoll_wait_nonblock::<U>(a, b, c, d, true),
            23 => self.dup::<U>(a as i32 as isize as usize, None, 0, false),
            24 => {
                let oldfd = a as i32 as isize as usize;
                let newfd = b as i32 as isize as usize;
                let flags = c as u32 as usize;
                if flags & !O_CLOEXEC != 0 || oldfd == newfd {
                    Err(EINVAL)
                } else {
                    self.dup::<U>(oldfd, Some(newfd), 0, flags != 0)
                }
            }
            25 => self.fcntl::<U, R>(fs, a as i32 as isize as usize, b, c),
            26 => self.inotify_init1::<U>(a),
            27 => self.inotify_add_watch::<U, R>(fs, a, b, c as u32),
            28 => self.inotify_rm_watch(a, b as i32),
            29 => self.ioctl::<U, R>(fs, a, b, c),
            33 => self.mknod::<U, R>(fs, a, b, c as u16, d as u32),
            34 => self.mkdir::<U, R>(fs, a, b, c as u16),
            35 => self.unlink::<U, R>(fs, a, b, c),
            36 => self.symlink_at::<U, R>(fs, a, b, c),
            37 => self.link_at::<U, R>(fs, a, b, c, d, e as u32),
            38 | 276 => self.rename::<U, R>(fs, a, b, c, d, if id == 38 { 0 } else { e }),
            39 | 40 | 268 | 428 | 429 | 430 | 432 | 433 | 442
                if (id != 428 || c & 1 != 0)
                    && !self
                        .credentials
                        .capable(crate::linux_credentials::CAP_SYS_ADMIN) =>
            {
                Err(-1)
            }
            39 => self.unmount::<U, R>(fs, a, b),
            40 => self.mount::<U, R>(fs, a, b, c, d, e),
            43 => self
                .metadata_at::<U, R>(fs, AT_FDCWD as usize, a, 0)
                .and_then(|node| self.statfs::<U, R>(fs, node.path(), b)),
            44 if matches!(self.open_file(a)?.1.object, Object::FsContext) => {
                statfs::anonymous::<U>(b)
            }
            44 => match self.open_file(a)?.1.object {
                Object::Node(_) | Object::Fifo(_) => self
                    .fd_metadata(fs, a)
                    .and_then(|node| self.statfs::<U, R>(fs, node.path(), b)),
                Object::PipeRead(_) | Object::PipeWrite(_) => statfs::pipefs::<U>(b),
                Object::UnixStream(_) | Object::UnixSocket(_) => statfs::sockfs::<U>(b),
                #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
                Object::Socket(_) => statfs::sockfs::<U>(b),
                Object::FsContext
                | Object::MountNs(_)
                | Object::EventFd(_)
                | Object::Epoll(_)
                | Object::TimerFd(_)
                | Object::Inotify(_)
                | Object::Fanotify(_) => statfs::anonymous::<U>(b),
                Object::Stdin | Object::Console => statfs::anonymous::<U>(b),
            },
            46 => self.truncate_file::<U, R>(fs, a, b as i64),
            47 => self.fallocate::<U, R>(fs, a, b as u32, c as i64, d as i64),
            48 | 439 => self.access_at::<U, R>(
                fs,
                a as i32 as isize as usize,
                b,
                c as u32,
                if id == 48 { 0 } else { d as u32 as usize },
            ),
            49 => self.chdir::<U, R>(fs, a),
            50 => self.fchdir(fs, a),
            51 => self.chroot::<U, R>(fs, a),
            52..=55 | 452 => self.change_permissions::<U, R>(fs, id, args),
            57 => self.close(a as i32 as isize as usize).map(|()| 0),
            97 => {
                const CLONE_FS: usize = 0x200;
                const CLONE_FILES: usize = 0x400;
                const CLONE_NEWNS: usize = 0x0002_0000;
                if a & !(CLONE_FS | CLONE_FILES | CLONE_NEWNS) != 0 {
                    return Err(EINVAL);
                }
                if a & CLONE_NEWNS != 0
                    && !self
                        .credentials
                        .capable(crate::linux_credentials::CAP_SYS_ADMIN)
                {
                    return Err(-1);
                }
                if a & CLONE_FILES != 0 {
                    self.unshare_files()?;
                }
                if a & CLONE_FS != 0 {
                    self.unshare_fs()?;
                }
                if a & CLONE_NEWNS != 0 {
                    self.unshare_mount_ns()?;
                }
                Ok(0)
            }
            442 => self.mount_setattr::<U, R>(fs, args),
            428 => self.open_tree::<U, R>(fs, a, b, c as u32 as usize),
            429 => self.move_mount_at::<U, R>(fs, args),
            430 => self.fsopen::<U>(a, b as u32),
            431 => self.fsconfig::<U, R>(fs, a as u32 as usize, b as u32, c, d, e as i32),
            432 => self.fsmount::<U>(a as u32 as usize, b as u32, c as u32),
            433 => self.fspick::<U, R>(fs, a, b, c as u32),
            436 => self.close_range(a as u32, b as u32, c as u32),
            59 => self.pipe::<U>(a, b),
            61 => self.getdents::<U, R>(fs, a, b, c),
            62 => self.seek(fs, a, b as i64, c),
            71 => self.sendfile::<U, R>(fs, a, b, c, d),
            73 => self.poll::<U>(a, b, c, d),
            78 => self.read_link::<U, R>(fs, a, b, c, d),
            79 => self.stat_at::<U, R>(fs, a, b, c, d),
            80 => self
                .fd_metadata(fs, a)
                .and_then(|meta| write_stat::<U>(b, meta.meta, self.stat_device(meta.inode))),
            81 => {
                // Linux sync has no error return. Only writable mounts can
                // contain outstanding device writes.
                if let Ok(mut volume) = self.fat_media() {
                    let _ = self.mount.borrow().flush(&mut volume);
                }
                if let Ok(mut volume) = self.ext2_media() {
                    let _ = self
                        .ext2_mount
                        .borrow()
                        .sync(&mut volume, U::realtime().map(|t| t.0));
                }
                Ok(0)
            }
            82 | 83 => self.sync_file(fs, a),
            84 => self.sync_file_range(fs, a, b as i64, c as i64, d as u32),
            85 => self.timerfd_create::<U>(a as i32, b),
            86 => self.timerfd_settime::<U>(a, b, c, d),
            87 => self.timerfd_gettime::<U>(a, b),
            262 => self.fanotify_init::<U>(a as u32, b as u32),
            263 => self.fanotify_mark::<U, R>(fs, a, b as u32, c as u64, d, e),
            264 => self.name_to_handle_at::<U, R>(fs, a, b, c, d, e),
            267 => {
                let file = self.open_file(a)?.1;
                if file.object.inode().is_some_and(fat::contains) {
                    self.mount.borrow().flush(&mut self.fat_media()?)?;
                } else if file.object.inode().is_some_and(ext2::contains) {
                    self.ext2_mount
                        .borrow()
                        .sync(&mut self.ext2_media()?, U::realtime().map(|t| t.0))?;
                }
                Ok(0)
            }
            268 => self.setns(a as i32 as isize as usize, b),
            88 => self.set_times::<U, R>(fs, a, b, c, d),
            166 => {
                let prior =
                    core::mem::replace(&mut self.paths[self.fs_index].umask, a as u16 & 0o777);
                Ok(usize::from(prior))
            }
            190..=193 => self.semaphore_call::<U>(id, args),
            198 => self.new_unix_socket::<U>(a as u32, b as u32 as usize, c as u32),
            199 => self.socket_pair::<U>(a as u32, b as u32 as usize, c as u32, d),
            200..=212 | 242 | 243 | 269 => {
                self.open_file(a)?;
                Err(-88)
            }
            213 => self.readahead(fs, a, b as i64, c),
            223 => self.fadvise64(fs, a, b as i64, c as i64, d as u32),
            270 => self.process_vm_readv::<U>(args),
            279 => self.memfd_create::<U>(a, b as u32),
            285 => self.copy_file_range::<U, R>(fs, args),
            291 if d & 0x8000_0000 == 0 => self.metadata_at::<U, R>(fs, a, b, c).and_then(|meta| {
                U::store(e, &self.statx_record(meta))?;
                Ok(0)
            }),
            291 => Err(EINVAL),
            _ => Err(ENOSYS),
        }
    }

    fn fd(&self, fd: usize) -> Result<Fd> {
        self.fd_in(self.table_id(), fd)
    }

    fn fd_in(&self, table: usize, fd: usize) -> Result<Fd> {
        self.tables[table].entries.get(fd).ok_or(EBADF)
    }

    fn open_file(&self, fd: usize) -> Result<(usize, OpenFile)> {
        let slot = self.fd(fd)?.slot();
        Ok((slot, self.files[slot].expect("open description")))
    }

    pub(super) fn mapping_metadata<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        shared_write: bool,
    ) -> Result<(Metadata, bool)> {
        let (_, file) = self.open_file(fd)?;
        let Object::Node(inode) = file.object else {
            return Err(ENODEV);
        };
        if file.flags & O_PATH != 0 {
            return Err(EBADF);
        }
        let access = file.flags & 3;
        if access == 1 || shared_write && access != 2 {
            return Err(-13);
        }
        let logical = self.metadata(fs, inode)?;
        if !logical.is_file() || procfs::is_proc(inode) {
            return Err(ENODEV);
        }
        let mut writable = access == 2 && self.check_mount_write(file.mount).is_ok();
        if shared_write {
            self.check_mount_write(file.mount)?;
        }
        // A mapping pins one backing object. Later copy-up cannot retarget
        // faults in a read-only or private mapping of the lower file.
        let real = if overlay::contains(inode) {
            writable &= self.overlay_check_writable(inode).is_ok();
            if shared_write {
                self.overlay_copy_up_file(fs, inode, false, None)?
            } else {
                self.overlay_real_inode(inode)?
            }
        } else {
            inode
        };
        if fat::contains(real) || procfs::is_proc(real) || overlay::contains(real) {
            return Err(ENODEV);
        }
        let meta = self.metadata(fs, real)?;
        if !meta.is_file() {
            return Err(ENODEV);
        }
        if shared_write {
            self.check_tmpfs_writable(real)?;
            if ext2::contains(real) {
                return Err(if self.ext2_mount.borrow().writable() {
                    ENODEV
                } else {
                    EROFS
                });
            }
            if real < FIRST_INODE {
                return Err(EROFS);
            }
        }
        let sealed = real >= FIRST_INODE && self.ram.borrow().has_write_seal(real);
        if shared_write && sealed {
            return Err(-1);
        }
        Ok((
            meta,
            writable && real >= FIRST_INODE && !sealed && self.check_tmpfs_writable(real).is_ok(),
        ))
    }

    /// 从页对齐的文件偏移取得一个映射页。RAM 路径保留写权限信息，
    /// 只读盘路径按本页实际文件长度检查短读，文件末页无需读满整个块。
    /// Take a reference to one file page without changing the open-file offset.
    /// The last partial page is zero-padded; whole pages beyond EOF cannot be
    /// installed by this eager pager. Historical EXT4 media stay read-only.
    #[cfg(test)]
    pub(crate) fn map_file_page<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        offset: usize,
        writable: bool,
    ) -> Result<FilePage> {
        if !offset.is_multiple_of(ram::BLOCK) {
            return Err(EINVAL);
        }
        let (meta, may_write) = self.mapping_metadata(fs, fd, writable)?;
        let inode = meta.inode;
        if offset as u64 >= meta.size {
            return Err(-6); // ENXIO
        }
        if inode >= FIRST_INODE {
            let mut page = self.ram.borrow_mut().map_ram(inode, offset)?;
            page.may_write = may_write;
            return Ok(page);
        }
        if writable {
            return Err(EROFS);
        }
        let runtime = self.runtime_file(inode);
        self.ram
            .borrow_mut()
            .map_disk(inode, offset as u64, |data| {
                let size = match runtime {
                    Some(file) => file.read(offset as u64, data),
                    None => fs.read_file_at(inode, offset as u64, data).map_err(errno)?,
                };
                let expected = (meta.size - offset as u64).min(data.len() as u64) as usize;
                (size == expected).then_some(()).ok_or(EIO)
            })
    }

    #[cfg(test)]
    pub(crate) fn retain_file_page(&mut self, page: FilePage) {
        self.ram.borrow_mut().retain(page);
    }

    #[cfg(test)]
    pub(crate) fn release_file_page(&mut self, page: FilePage) {
        let released = self.ram.borrow_mut().release(page);
        if let Some(inode) = released {
            self.collect(inode);
        }
    }

    fn fd_limit<U: User>() -> usize {
        U::nofile_limit().min(MAX_FDS)
    }

    fn next_fd<U: User>(&self, minimum: usize) -> Result<usize> {
        self.table()
            .entries
            .next_free(minimum, Self::fd_limit::<U>())
    }

    fn next_open_fd<U: User>(&mut self) -> Result<usize> {
        let fd = self.next_fd::<U>(0)?;
        if self.first_free_file >= MAX_OPEN_FILES
            || self.files[self.first_free_file..]
                .iter()
                .all(Option::is_some)
        {
            return Err(ENFILE);
        }
        self.table_mut().entries.ensure_slot(fd)?;
        Ok(fd)
    }

    fn install(&mut self, fd: usize, object: Object, flags: usize) -> usize {
        let mount = object.inode().map_or(0, |i| self.mount_id(i));
        self.install_at(fd, object, flags, mount)
    }

    fn install_at(&mut self, fd: usize, object: Object, flags: usize, mount: u32) -> usize {
        let rel = self.files[self.first_free_file..]
            .iter()
            .position(Option::is_none)
            .expect("free description");
        let slot = self.first_free_file + rel;
        self.first_free_file = slot + 1;
        self.open_end = self.open_end.max(slot + 1);
        self.files[slot] = Some(OpenFile {
            mount,
            object,
            device: None,
            flags: flags & !O_CLOEXEC,
            offset: 0,
            references: 1,
            advisory_lock: AdvisoryLock::Unlocked,
            async_owner: lease::AsyncOwner::NONE,
            async_sig: 0,
            nonotify: false,
            regular_seek: false,
        });
        self.open_names[slot].len = 0;
        self.open_names[slot].parent = 0;
        self.table_mut()
            .entries
            .set_reserved(fd, Fd::new(slot, flags & O_CLOEXEC != 0));
        slot
    }

    /// Linux flock belongs to the open description shared by dup and fork.
    /// An incompatible lock on another description uses the existing wait loop.
    fn flock(&mut self, fd: usize, operation: u32) -> IoResult {
        const LOCK_NB: u32 = 4;
        let (slot, file) = self.open_file(fd)?;
        let requested = match operation & !LOCK_NB {
            1 => AdvisoryLock::Shared,
            2 => AdvisoryLock::Exclusive,
            8 => AdvisoryLock::Unlocked,
            _ => return Err(EINVAL.into()),
        };
        let Object::Node(inode) = file.object else {
            return Err((-95).into()); // EOPNOTSUPP
        };
        if file.advisory_lock == requested {
            return Ok(0);
        }
        if file.advisory_lock != AdvisoryLock::Unlocked {
            // A conversion relinquishes the old lock before competing for
            // the new mode, including when LOCK_NB subsequently fails.
            self.files[slot]
                .as_mut()
                .expect("open description")
                .advisory_lock = AdvisoryLock::Unlocked;
            self.notify_lock_release();
        }
        if requested == AdvisoryLock::Unlocked {
            return Ok(0);
        }
        if self.files[..self.open_end].iter().flatten().any(|other| {
            matches!(other.object, Object::Node(owner) if owner == inode)
                && other.advisory_lock != AdvisoryLock::Unlocked
                && (other.advisory_lock == AdvisoryLock::Exclusive
                    || requested == AdvisoryLock::Exclusive)
        }) {
            return Err(if operation & LOCK_NB == 0 {
                IoError::WouldBlock
            } else {
                IoError::Errno(-11) // EWOULDBLOCK
            });
        }
        self.files[slot]
            .as_mut()
            .expect("open description")
            .advisory_lock = requested;
        Ok(0)
    }

    fn notify_lock_release(&mut self) {
        self.pipes.generation = self.pipes.generation.wrapping_add(1);
    }

    fn close(&mut self, fd: usize) -> Result<()> {
        self.close_inner(fd, true)
    }

    fn clear_fd(&mut self, fd: usize, reclaim_empty: bool) {
        let table = self.table_mut();
        table.entries.clear(fd, reclaim_empty);
        table.closed = table.closed.wrapping_add(1);
    }

    // 中间空槽可被下一次分配复用，只有连续的空尾部才能缩短遍历上界。
    // 不能移动仍在使用的槽来填洞，其他描述符保存的是槽号。
    fn retire_slot(&mut self, slot: usize) {
        self.files[slot] = None;
        while self.open_end != 0 && self.files[self.open_end - 1].is_none() {
            self.open_end -= 1;
        }
        self.first_free_file = self.first_free_file.min(slot);
    }

    // 关闭有两个时刻。先撤掉本表中的编号并处理与该编号关联的等待，
    // 再放下打开描述的引用。dup 或共享表仍可能让端点继续存活。
    fn close_inner(&mut self, fd: usize, reclaim_empty: bool) -> Result<()> {
        let slot = self.fd(fd)?.slot();
        let id = self.table_id();
        self.clear_fd(fd, reclaim_empty);
        let table = &self.tables[id];
        // Only a shared table can have another task waiting on this fd.
        // Final endpoint release publishes its own readiness change below.
        if self
            .record_locks
            .close(id, fd, slot, self.files[slot].expect("open description"))
            || table.users > 1
        {
            self.notify_lock_release();
        }
        self.dnotifies.remove_table_slot(id, slot);
        self.release_reference(slot);
        Ok(())
    }

    // 只有最后一份引用消失时才处理底层对象。这里收到的是打开描述槽号，
    // 不必再从已清除、甚至已复用的 fd 反查对象。
    /// Queued SCM_RIGHTS hold open descriptions without occupying an fd.
    fn release_reference(&mut self, slot: usize) {
        let file = self.files[slot].as_mut().expect("open description");
        file.references -= 1;
        if file.references == 0 {
            let object = file.object;
            let device = file.device;
            let mount = file.mount;
            let flags = file.flags;
            let nonotify = file.nonotify;
            let locked = file.advisory_lock != AdvisoryLock::Unlocked;
            self.cgroups.close(slot);
            let leased = self.leases.release_slot(slot);
            let ofd_locked = self.record_locks.release_description(slot);
            self.cancel_fanotify_slot(slot);
            self.dnotifies.remove_slot(slot);
            self.epolls.get_mut().remove_open_slot(slot);
            if let Object::Node(inode) = object
                && flags & O_PATH == 0
                && !nonotify
                && (self.inotifies.has_watches() || self.fanotifies.has_marks())
            {
                let is_dir = if inode >= FIRST_INODE {
                    self.ram
                        .borrow()
                        .metadata(inode)
                        .is_ok_and(|m| m.is_directory())
                } else if overlay::contains(inode) {
                    self.overlay.borrow().node(inode).is_ok_and(|n| n.is_dir)
                } else if fat::contains(inode) {
                    self.mount.borrow().is_dir(inode)
                } else if ext2::contains(inode) {
                    self.ext2_media()
                        .is_ok_and(|mut disk| self.ext2_mount.borrow().is_dir(&mut disk, inode))
                } else {
                    false
                };
                let mask = if flags & 3 != 0 {
                    inotify::IN_CLOSE_WRITE
                } else {
                    inotify::IN_CLOSE_NOWRITE
                };
                self.notify_inode_by_slot(slot, inode, mask, is_dir);
            }
            self.retire_slot(slot);
            if locked || leased || ofd_locked {
                self.notify_lock_release();
            }
            match object {
                Object::Node(inode) => {
                    if let Some(dev) = device {
                        self.maybe_autoclear_loop(dev);
                    }
                    self.collect(inode);
                }
                #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
                Object::Socket(socket) => socket.close(),
                Object::PipeRead(index) => {
                    self.pipes.close(&mut self.ram.borrow_mut(), index, true)
                }
                Object::PipeWrite(index) => {
                    self.pipes.close(&mut self.ram.borrow_mut(), index, false)
                }
                Object::Fifo(end) => self.close_fifo(end),
                Object::UnixStream(stream) => {
                    self.close_local(stream.local);
                    stream.close(&mut self.ram.borrow_mut(), &mut self.pipes)
                }
                Object::UnixSocket(id) => self.close_local(id),
                Object::FsContext => self.close_context(slot),
                Object::MountNs(ns) => self.release_mount_ns(ns),
                Object::EventFd(index) => {
                    self.eventfds.close(index);
                    self.pipes.generation = self.pipes.generation.wrapping_add(1);
                    self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
                }
                Object::Epoll(index) => {
                    self.epolls.get_mut().close(index);
                    self.pipes.generation = self.pipes.generation.wrapping_add(1);
                    self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
                }
                Object::TimerFd(index) => {
                    self.timerfds.close(index);
                    self.pipes.generation = self.pipes.generation.wrapping_add(1);
                    self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
                }
                Object::Inotify(index) => {
                    let watched: alloc::vec::Vec<u32> = self
                        .inotifies
                        .watches(index)
                        .iter()
                        .map(|w| w.inode)
                        .filter(|&ino| overlay::contains(ino))
                        .collect();
                    self.inotifies.close(index);
                    for ino in watched {
                        self.collect_overlay(ino);
                    }
                    self.pipes.generation = self.pipes.generation.wrapping_add(1);
                    self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
                }
                Object::Fanotify(index) => {
                    self.fanotifies.close(index);
                    self.pipes.generation = self.pipes.generation.wrapping_add(1);
                    self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
                }
                Object::Stdin | Object::Console => {}
            }
            self.release_detached(mount);
        }
    }

    fn close_range(&mut self, first: u32, last: u32, flags: u32) -> Result<usize> {
        if first > last || flags & !(CLOSE_RANGE_UNSHARE | CLOSE_RANGE_CLOEXEC) != 0 {
            return Err(EINVAL);
        }
        if flags & CLOSE_RANGE_UNSHARE != 0 {
            self.unshare_files()?;
        }
        let start = first as usize;
        if start >= MAX_FDS {
            return Ok(0);
        }
        let end = (last as usize).min(MAX_FDS - 1);
        if flags & CLOSE_RANGE_CLOEXEC != 0 {
            self.table_mut().entries.set_cloexec_range(start, end);
        } else {
            let mut fd = start;
            while let Some((open_fd, _)) = self.table().entries.next_open_from(fd) {
                if open_fd > end {
                    break;
                }
                self.close(open_fd)?;
                fd = open_fd + 1;
            }
        }
        Ok(0)
    }

    // 目标表项单独保存 CLOEXEC，引用计数和当前位置归源 slot 所有。
    // 定位写入不推进共享位置，顺序读写的进度则会被两个 fd 同时观察到。
    fn dup<U: User>(
        &mut self,
        fd: usize,
        exact: Option<usize>,
        minimum: usize,
        cloexec: bool,
    ) -> Result<usize> {
        let slot = self.fd(fd)?.slot();
        let target = if let Some(target) = exact {
            if target >= Self::fd_limit::<U>() {
                return Err(EBADF);
            }
            self.table_mut().entries.ensure_slot(target)?;
            if self.table().entries.get(target).is_some() {
                // Keep the already-allocated high chunk so replacement cannot
                // fail with ENOMEM after closing the previous descriptor.
                self.close_inner(target, false)?;
            }
            target
        } else {
            let target = self.next_fd::<U>(minimum)?;
            self.table_mut().entries.ensure_slot(target)?;
            target
        };
        self.files[slot]
            .as_mut()
            .expect("open description")
            .references += 1;
        self.table_mut()
            .entries
            .set_reserved(target, Fd::new(slot, cloexec));
        Ok(target)
    }

    // 成对创建时同时检查两个编号和两个打开描述槽。高位表的扩容也可能失败，
    // 先完成预留可避免把只有一端可用的管道或套接字对交给调用方。
    fn next_fd_pair<U: User>(&mut self) -> Result<[usize; 2]> {
        let first = self.next_fd::<U>(0)?;
        let second = self.next_fd::<U>(first + 1)?;
        if self
            .files
            .iter()
            .filter(|slot| slot.is_none())
            .take(2)
            .count()
            != 2
        {
            return Err(ENFILE);
        }
        self.table_mut().entries.ensure_slot(first)?;
        self.table_mut().entries.ensure_slot(second)?;
        Ok([first, second])
    }

    fn store_fd_pair<U: User>(ptr: usize, [first, second]: [usize; 2]) -> Result<()> {
        let mut result = [0; 8];
        result[..4].copy_from_slice(&(first as i32).to_le_bytes());
        result[4..].copy_from_slice(&(second as i32).to_le_bytes());
        U::store(ptr, &result)
    }

    // Apply pipe-max-size only to newly allocated pipe and FIFO buffers.
    // Existing descriptions keep their capacity even after a credential change.
    fn initial_pipe_capacity(&self) -> usize {
        if self
            .credentials
            .capable(crate::linux_credentials::CAP_SYS_RESOURCE)
        {
            pipe::DEFAULT_CAPACITY
        } else {
            pipe::DEFAULT_CAPACITY.min(procfs::pipe_max_size())
        }
    }

    fn pipe<U: User>(&mut self, ptr: usize, flags: usize) -> Result<usize> {
        if flags & !(O_NONBLOCK | O_CLOEXEC | O_DIRECT) != 0 {
            return Err(EINVAL);
        }
        let [first, second] = self.next_fd_pair::<U>()?;
        let index = self.pipes.free_slots().next().ok_or(ENFILE)?;
        Self::store_fd_pair::<U>(ptr, [first, second])?;
        let privileged = self.credentials.capable(
            crate::linux_credentials::CAP_SYS_RESOURCE | crate::linux_credentials::CAP_SYS_ADMIN,
        );
        self.pipes.activate_for_user(
            index,
            flags & O_DIRECT != 0,
            self.credentials.uid.effective,
            privileged,
            self.initial_pipe_capacity(),
        );
        self.install(first, Object::PipeRead(index), flags);
        self.install(second, Object::PipeWrite(index), flags | 1);
        Ok(0)
    }

    fn poll<U: User>(
        &self,
        ptr: usize,
        nfds: usize,
        timeout: usize,
        sigmask: usize,
    ) -> Result<usize> {
        // The synchronous adapter has no process-level signal mask.
        if sigmask != 0 {
            return Err(ENOSYS);
        }
        let nfds = nfds as u32 as usize;
        if nfds > Self::fd_limit::<U>() {
            return Err(EINVAL);
        }
        let timeout = Self::poll_timeout::<U>(timeout)?;
        self.poll_ready::<U>(ptr, nfds, timeout.is_some_and(|limit| limit.is_zero()))?
            .0
            .ok_or(ENOSYS)
    }

    /// Copy the relative timeout before the calling task enters a wait queue.
    pub(crate) fn poll_timeout<U: User>(timeout: usize) -> Result<Option<Duration>> {
        if timeout == 0 {
            return Ok(None);
        }
        let mut time = [0; 16];
        U::load(timeout, &mut time)?;
        let sec = i64::from_le_bytes(time[..8].try_into().unwrap());
        let nano = i64::from_le_bytes(time[8..].try_into().unwrap());
        if sec < 0 || !(0..1_000_000_000).contains(&nano) {
            return Err(EINVAL);
        }
        Ok(Some(Duration::new(sec as u64, nano as u32)))
    }

    /// Snapshot readiness. None means the caller can release VFS state and
    /// wait for an event. A zero timeout or an expired deadline returns zero.
    pub(crate) fn poll_ready<U: User>(
        &self,
        ptr: usize,
        nfds: usize,
        expired: bool,
    ) -> Result<(Option<usize>, bool)> {
        const POLL_CHUNK: usize = 64;
        if nfds > MAX_FDS {
            return Err(EINVAL);
        }
        if nfds == 0 {
            return Ok((expired.then_some(0), false));
        }
        let total_bytes = nfds.checked_mul(8).ok_or(EINVAL)?;
        if !U::check(ptr, total_bytes, true) {
            return Err(EFAULT);
        }
        let mut buf = [0u8; POLL_CHUNK * 8];
        let mut count = 0;
        let mut sockets = false;
        let mut tcp_polled = false;
        let mut offset = 0;
        while offset < nfds {
            let chunk = (nfds - offset).min(POLL_CHUNK);
            let frame = &mut buf[..chunk * 8];
            let chunk_ptr = ptr.checked_add(offset * 8).ok_or(EFAULT)?;
            U::load(chunk_ptr, frame)?;
            for item in frame.as_chunks_mut::<8>().0 {
                let fd = i32::from_le_bytes(item[..4].try_into().unwrap());
                let requested = u16::from_le_bytes(item[4..6].try_into().unwrap());
                let events = if fd < 0 {
                    0
                } else if let Ok((ready, always, is_socket)) =
                    self.fd_events(fd as usize, &mut tcp_polled)
                {
                    sockets |= is_socket;
                    (requested & ready) | always
                } else {
                    POLLNVAL
                };
                count += usize::from(events != 0);
                item[6..8].copy_from_slice(&events.to_le_bytes());
            }
            offset += chunk;
        }
        if count == 0 && !expired {
            return Ok((None, sockets));
        }
        if nfds <= POLL_CHUNK {
            U::store(ptr, &buf[..nfds * 8])?;
            return Ok((Some(count), sockets));
        }
        let mut offset = 0;
        while offset < nfds {
            let chunk = (nfds - offset).min(POLL_CHUNK);
            let frame = &mut buf[..chunk * 8];
            let chunk_ptr = ptr.checked_add(offset * 8).ok_or(EFAULT)?;
            U::load(chunk_ptr, frame)?;
            for item in frame.as_chunks_mut::<8>().0 {
                let fd = i32::from_le_bytes(item[..4].try_into().unwrap());
                let requested = u16::from_le_bytes(item[4..6].try_into().unwrap());
                let events = if fd < 0 {
                    0
                } else if let Ok((ready, always, _)) = self.fd_events(fd as usize, &mut tcp_polled)
                {
                    (requested & ready) | always
                } else {
                    POLLNVAL
                };
                item[6..8].copy_from_slice(&events.to_le_bytes());
            }
            U::store(chunk_ptr, frame)?;
            offset += chunk;
        }
        Ok((Some(count), sockets))
    }

    /// Readiness and unconditional poll flags from the same descriptor snapshot.
    fn fd_events(&self, fd: usize, tcp_polled: &mut bool) -> Result<(u16, u16, bool)> {
        self.fd_events_in(self.table_id(), fd, tcp_polled)
    }

    fn fd_events_in(
        &self,
        table: usize,
        fd: usize,
        tcp_polled: &mut bool,
    ) -> Result<(u16, u16, bool)> {
        let slot = self.fd_in(table, fd)?.slot();
        self.slot_events(slot, 0, tcp_polled).ok_or(EBADF)
    }

    pub(super) fn slot_events(
        &self,
        slot: usize,
        depth: u8,
        _tcp_polled: &mut bool,
    ) -> Option<(u16, u16, bool)> {
        let file = self.files[slot]?;
        if file.flags & O_PATH != 0 {
            return None;
        }
        let (ready, always) = match file.object {
            #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
            Object::Socket(socket) => {
                let (ready, always) = socket.events(_tcp_polled);
                return Some((ready, always, true));
            }
            Object::PipeRead(index) => self.pipes.events(index, true),
            Object::PipeWrite(index) => self.pipes.events(index, false),
            Object::Fifo(end) => self.pipes.fifo_events(end),
            Object::UnixStream(stream) => stream.events(&self.pipes),
            Object::UnixSocket(id) => self.unix.events(id),
            Object::FsContext | Object::MountNs(_) => (0, 0),
            Object::EventFd(index) => self.eventfds.events(index),
            Object::TimerFd(index) => self.timerfds.events(index),
            Object::Inotify(index) => self.inotifies.events(index),
            Object::Fanotify(index) => self.fanotifies.events(index),
            Object::Epoll(index) => return Some(self.epoll_events(index, depth)),
            Object::Node(_) if file.device == Some(rtc::RTC0) => (0, 0),
            // Regular files, console output and suite stdin (EOF) never block.
            Object::Node(_) | Object::Stdin | Object::Console => {
                (POLLIN | POLLRDNORM | POLLOUT | POLLWRNORM, 0)
            }
        };
        Some((ready, always, false))
    }

    fn fcntl<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        command: usize,
        arg: usize,
    ) -> Result<usize> {
        const F_SETPIPE_SZ: usize = 1031;
        const F_GETPIPE_SZ: usize = 1032;
        const F_ADD_SEALS: usize = 1033;
        const F_GET_SEALS: usize = 1034;
        let descriptor = self.fd(fd)?;
        let slot = descriptor.slot();
        let object = self.files[slot].expect("open description").object;
        let flags = self.files[slot].expect("open description").flags;
        match command {
            0 | 1030 if arg < Self::fd_limit::<U>() => {
                self.dup::<U>(fd, None, arg, command == 1030)
            }
            1 => Ok(usize::from(descriptor.cloexec())),
            2 => {
                self.table_mut()
                    .entries
                    .set_reserved(fd, Fd::new(slot, arg & 1 != 0));
                Ok(0)
            }
            3 => Ok(flags),
            4 => {
                if flags & O_PATH != 0 {
                    return Err(EBADF);
                }
                let mut mask = O_APPEND | O_NONBLOCK | O_ASYNC | O_DIRECT;
                if let Object::Node(inode) = object {
                    if arg & !flags & O_NOATIME != 0
                        && !self.owns_or_capable(self.metadata(fs, inode)?.uid)
                    {
                        return Err(-1);
                    }
                    mask |= O_NOATIME;
                }
                if let Object::Node(inode) = object
                    && inode >= FIRST_INODE
                    && self.ram.borrow().is_append(inode)
                    && arg & O_APPEND == 0
                {
                    return Err(-1); // EPERM
                }
                match object {
                    Object::PipeRead(index) | Object::PipeWrite(index) => {
                        self.pipes.set_packet_mode(index, arg & O_DIRECT != 0)?;
                    }
                    Object::Fifo(end) => {
                        self.pipes.set_packet_mode(end.queue, arg & O_DIRECT != 0)?;
                    }
                    _ => {}
                }
                self.files[slot].as_mut().expect("open description").flags =
                    (flags & !mask) | (arg & mask);
                Ok(0)
            }
            lease::F_SETOWN
            | lease::F_GETOWN
            | lease::F_SETSIG
            | lease::F_GETSIG
            | lease::F_SETOWN_EX
            | lease::F_GETOWN_EX => self.fcntl_owner_or_sig::<U>(fd, command, arg),
            lease::F_SETLEASE | lease::F_GETLEASE => self.fcntl_lease::<U, R>(fs, fd, command, arg),
            dnotify::F_NOTIFY => self.fcntl_notify(fs, fd, arg),
            F_GETPIPE_SZ => match object {
                Object::PipeRead(index) | Object::PipeWrite(index) => {
                    Ok(self.pipes.capacity(index))
                }
                Object::Fifo(end) => Ok(self.pipes.capacity(end.queue)),
                _ => Err(EINVAL),
            },
            F_SETPIPE_SZ => {
                let index = match object {
                    Object::PipeRead(index) | Object::PipeWrite(index) => index,
                    Object::Fifo(end) => end.queue,
                    _ => return Err(EINVAL),
                };
                self.pipes.resize(
                    &self.ram.borrow(),
                    index,
                    arg,
                    self.credentials
                        .capable(crate::linux_credentials::CAP_SYS_RESOURCE),
                )
            }
            F_GET_SEALS => {
                if flags & O_PATH != 0 {
                    return Err(EBADF);
                }
                match object {
                    Object::Node(inode) if inode >= FIRST_INODE => {
                        self.ram.borrow().seals(inode).map(|seals| seals as usize)
                    }
                    _ => Err(EINVAL),
                }
            }
            F_ADD_SEALS => {
                if flags & O_PATH != 0 {
                    return Err(EBADF);
                }
                let Object::Node(inode) = object else {
                    return Err(EINVAL);
                };
                if inode < FIRST_INODE {
                    return Err(EINVAL);
                }
                let _ = self.ram.borrow().seals(inode)?;
                if flags & 3 == 0 {
                    return Err(-1); // EPERM
                }
                let seals = u32::try_from(arg).map_err(|_| EINVAL)?;
                self.ram.borrow_mut().add_seals(inode, seals)?;
                Ok(0)
            }
            _ => Err(EINVAL),
        }
    }

    fn memfd_create<U: User>(&mut self, name_ptr: usize, flags: u32) -> Result<usize> {
        const MFD_CLOEXEC: u32 = 0x0001;
        const MFD_ALLOW_SEALING: u32 = 0x0002;
        const MFD_HUGETLB: u32 = 0x0004;
        const MFD_NOEXEC_SEAL: u32 = 0x0008;
        const MFD_EXEC: u32 = 0x0010;
        const MFD_HUGE_MASK: u32 = 0x3f << 26;
        const BASE_FLAGS: u32 = MFD_CLOEXEC | MFD_ALLOW_SEALING | MFD_NOEXEC_SEAL | MFD_EXEC;
        if flags & MFD_HUGETLB == 0 {
            if flags & !BASE_FLAGS != 0 {
                return Err(EINVAL);
            }
        } else if flags & !(BASE_FLAGS | MFD_HUGETLB | MFD_HUGE_MASK) != 0 {
            return Err(EINVAL);
        }
        if flags & MFD_NOEXEC_SEAL != 0 && flags & MFD_EXEC != 0 {
            return Err(EINVAL);
        }
        let mut full_name = [0u8; 255];
        full_name[..6].copy_from_slice(b"memfd:");
        let mut name_len = 0;
        loop {
            let addr = name_ptr.checked_add(name_len).ok_or(EFAULT)?;
            let mut byte = [0u8; 1];
            U::load(addr, &mut byte)?;
            if byte[0] == 0 {
                break;
            }
            if name_len == 249 {
                return Err(EINVAL);
            }
            full_name[6 + name_len] = byte[0];
            name_len += 1;
        }
        if flags & MFD_HUGETLB != 0 {
            return Err(EINVAL);
        }
        let fd = self.next_open_fd::<U>()?;
        let mut mode = 0o777u16;
        let mut seals = if flags & MFD_ALLOW_SEALING != 0 {
            0
        } else {
            ram::F_SEAL_SEAL
        };
        if flags & MFD_NOEXEC_SEAL != 0 {
            mode = 0o666;
            seals |= ram::F_SEAL_EXEC;
        }
        let inode = self.ram.borrow_mut().add_memfd(
            &full_name[..6 + name_len],
            mode,
            seals,
            U::realtime(),
        )?;
        self.assign_owner(inode, self.credentials.gid.fs);
        let status = 2 | if flags & MFD_CLOEXEC != 0 {
            O_CLOEXEC
        } else {
            0
        };
        let slot = self.install(fd, Object::Node(inode), status);
        self.files[slot].as_mut().unwrap().regular_seek = true;
        Ok(fd)
    }

    fn base<R: ReadAt>(&self, fs: &mut Ext4<'_, R>, fd: usize, path: &str) -> Result<PathRef> {
        if path.starts_with('/') {
            return Ok(self.paths[self.fs_index].root);
        }
        self.dirfd_inode(fs, fd)
    }

    fn metadata<R: ReadAt>(&self, fs: &mut Ext4<'_, R>, inode: u32) -> Result<Metadata> {
        if inode >= FIRST_INODE {
            self.ram.borrow().metadata(inode)
        } else if fat::contains(inode) {
            self.mount.borrow().metadata(inode)
        } else if ext2::contains(inode) {
            self.ext2_mount
                .borrow()
                .metadata(&mut self.ext2_media()?, inode)
        } else if overlay::contains(inode) {
            self.overlay_metadata(fs, inode)
        } else if let Some(file) = self.runtime_file(inode) {
            Ok(file.metadata(inode))
        } else if let Some(meta) = self.blocks.metadata(inode) {
            Ok(meta)
        } else if let Some(meta) = loopdev::metadata(inode) {
            Ok(meta)
        } else if let Some(meta) = ramdisk::metadata(
            inode,
            self.ramdisk.borrow().read_only(inode),
            self.blocks.has_primary_part2(),
        ) {
            Ok(meta)
        } else if inode == rtc::DEV || rtc::device_number(inode).is_some() {
            Ok(rtc::metadata(inode))
        } else if procfs::is_proc(inode) {
            if !self.proc_fresh {
                return Err(EPROC_STALE);
            }
            self.proc_metadata(inode)
        } else {
            self.directory_index.borrow_mut().metadata(fs, inode)
        }
    }

    fn lookup<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        parent: u32,
        name: &[u8],
    ) -> Result<Metadata> {
        let node = if fat::contains(parent) {
            match name {
                b"." => self.metadata(fs, parent)?,
                b".." => {
                    let parent = self.mounted_parent(fs, parent)?;
                    self.metadata(fs, parent)?
                }
                _ => self
                    .mount
                    .borrow_mut()
                    .lookup(&mut self.fat_media()?, parent, name)?,
            }
        } else if ext2::contains(parent) {
            match name {
                b"." => self.metadata(fs, parent)?,
                b".." => {
                    let parent = self.mounted_parent(fs, parent)?;
                    self.metadata(fs, parent)?
                }
                _ => self
                    .ext2_mount
                    .borrow()
                    .lookup(&mut self.ext2_media()?, parent, name)?,
            }
        } else if name == b".."
            && let Some(mount) = self.tmpfs_root(parent)
        {
            let parent = self.tmpfs_parent(fs, mount)?;
            self.metadata(fs, parent)?
        } else if overlay::contains(parent) {
            self.overlay_lookup(fs, parent, name)?
        } else {
            self.lookup_underlying(fs, parent, name)?
        };
        Ok(node)
    }

    fn located<R: ReadAt>(&self, fs: &mut Ext4<'_, R>, path: PathRef) -> Result<Located> {
        Ok(Located {
            meta: self.metadata(fs, path.inode)?,
            mount: path.mount,
        })
    }

    // Walk the attachment graph separately from the backend dentry lookup.
    // 处理 .. 时要同时跟踪挂载实例和目录节点。在挂载根处先识别被覆盖的
    // 目录，已分离的挂载不能再借旧的覆盖关系走回原命名空间。
    fn walk<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        mut parent: PathRef,
        name: &[u8],
    ) -> Result<Located> {
        if name == b".." {
            while let Some(m) = self.instance_at_root(parent) {
                if m.detached() {
                    return self.located(fs, parent);
                }
                if m.is_ns_root() {
                    break;
                }
                parent = m.covered;
            }
        }
        let meta = self.lookup(fs, parent.inode, name)?;
        let mount = if procfs::is_proc(meta.inode) {
            if procfs::is_proc(parent.inode) {
                parent.mount
            } else {
                self.proc_mount_for_root(parent.mount)
            }
        } else if parent.mount != 1
            && procfs::is_proc(parent.inode)
            && let Some(m) = self.instance_by_id(parent.mount)
            && m.is_proc_base()
        {
            m.covered.mount
        } else {
            parent.mount
        };
        let mut node = Located { meta, mount };
        if self.extra_mounts && !matches!(name, b"." | b"..") {
            let mut steps = 0;
            while (self.covered_bloom >> (node.inode & 63)) & 1 != 0
                && steps < self.instances.len()
                && let Some(m) = self
                    .instances
                    .iter()
                    .find(|m| m.covers(node.path(), parent.inode, name))
            {
                node = self.located(
                    fs,
                    PathRef {
                        inode: m.root,
                        mount: m.id,
                    },
                )?;
                steps += 1;
            }
        }
        Ok(node)
    }

    fn lookup_underlying<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        parent: u32,
        name: &[u8],
    ) -> Result<Metadata> {
        if name == b"." || (name == b".." && parent == ext4::ROOT) {
            let directory = self.metadata(fs, parent)?;
            return directory.is_directory().then_some(directory).ok_or(ENOTDIR);
        }
        if parent == ext4::ROOT && name == b"proc" {
            if !self.metadata(fs, parent)?.is_directory() {
                return Err(ENOTDIR);
            }
            return self.metadata(fs, procfs::ROOT);
        }
        if let Some(inode) = self.synthetic_overlay_lookup(parent, name) {
            return self.metadata(fs, inode);
        }
        if parent == rtc::DEV && name == b".." {
            return self.metadata(fs, ext4::ROOT);
        }
        if procfs::is_proc(parent) {
            if !self.metadata(fs, parent)?.is_directory() {
                return Err(ENOTDIR);
            }
            return self.metadata(fs, self.proc_lookup(parent, name)?);
        }
        if parent >= FIRST_INODE
            || parent == rtc::DEV
            || rtc::device_number(parent).is_some()
            || self.runtime_file(parent).is_some()
        {
            if !self.metadata(fs, parent)?.is_directory() {
                return Err(ENOTDIR);
            }
            if name == b".." && parent >= FIRST_INODE {
                return self.metadata(fs, self.ram.borrow().parent(parent)?);
            }
            if let Some(inode) = self.ram.borrow().child(parent, name) {
                return self.metadata(fs, inode);
            }
            return Err(ENOENT);
        }
        // These entries were created under a checked directory. Consult the
        // live overlay before reusing any checked lower entry for this name.
        if let Some(inode) = self.ram.borrow().child(parent, name) {
            return self.metadata(fs, inode);
        }
        self.directory_index.borrow_mut().child(fs, parent, name)
    }

    fn check_unmounted(&self, inode: u32) -> Result<()> {
        if self.instances.iter().any(|m| {
            !m.is_ns_root() && !m.is_proc_base() && (m.covered.inode == inode || m.root == inode)
        }) || inode == fat::FIRST
            || inode == ext2::ROOT
            || self.tmpfs_root(inode).is_some()
            || self.overlay_is_mount_root(inode)
            || self.overlay_uses_inode(inode)
            || self.mount.borrow().covered == inode
            || self.ext2_mount.borrow().covered == inode
            || self.tmpfs.iter().any(|mount| mount.covered == inode)
            || self.rtc.is_some_and(|devices| devices.directory == inode)
        {
            return Err(EBUSY);
        }
        Ok(())
    }

    /// Direct lookup for synthetic overlay entries without zero-initializing
    /// and scanning the full `overlay_entries` array on every path component.
    fn synthetic_overlay_lookup(&self, parent: u32, name: &[u8]) -> Option<u32> {
        if self.vm_memory.is_some() {
            if parent == ext4::ROOT {
                match name {
                    b"boot" => return Some(procfs::BOOT),
                    b"sys" => return Some(procfs::SYSFS_ROOT),
                    b"lib" if self.modules_parent == Some(procfs::LIB_DIR) => {
                        return Some(procfs::LIB_DIR);
                    }
                    _ => {}
                }
            } else if self.modules_parent == Some(parent)
                && parent != procfs::LIB_DIR
                && name == b"modules"
            {
                return Some(procfs::LIB_MODULES);
            }
        }
        if let Some(rtc) = self.rtc
            && (parent == ext4::ROOT || parent == rtc.directory)
        {
            for (inode, _, child) in rtc.entries(parent).into_iter().flatten() {
                if name == child {
                    return Some(inode);
                }
            }
            if rtc.directory == parent {
                let mut dev = [None; blocks::COUNT + loopdev::SLOTS + ramdisk::SLOTS];
                let loop_start = blocks::COUNT;
                let ramdisk_start = loop_start + loopdev::SLOTS;
                self.blocks.entries(&mut dev[..loop_start]);
                loopdev::entries(&mut dev[loop_start..ramdisk_start]);
                ramdisk::entries(&mut dev[ramdisk_start..], self.blocks.has_primary_part2());
                for (inode, _, child) in dev.into_iter().flatten() {
                    if name == child {
                        return Some(inode);
                    }
                }
            }
        }
        for (slot, file) in self.runtimes.iter().enumerate() {
            if file.is_some_and(|file| file.parent == parent) && name == runtime::NAMES[slot] {
                return Some(runtime::FIRST_INODE + slot as u32);
            }
        }
        None
    }

    fn overlay_entries(
        &self,
        parent: u32,
    ) -> [Option<rtc::DeviceEntry>;
        rtc::DEVICE_SLOTS + runtime::SLOTS + blocks::COUNT + loopdev::SLOTS + ramdisk::SLOTS + 3]
    {
        let mut entries = [None;
            rtc::DEVICE_SLOTS
                + runtime::SLOTS
                + blocks::COUNT
                + loopdev::SLOTS
                + ramdisk::SLOTS
                + 3];
        let block_start = rtc::DEVICE_SLOTS + runtime::SLOTS;
        let loop_start = block_start + blocks::COUNT;
        let ramdisk_start = loop_start + loopdev::SLOTS;
        let boot_slot = ramdisk_start + ramdisk::SLOTS;
        let sys_slot = boot_slot + 1;
        let modules_slot = sys_slot + 1;
        if let Some(rtc) = self.rtc {
            entries[..rtc::DEVICE_SLOTS].copy_from_slice(&rtc.entries(parent));
            if rtc.directory == parent {
                self.blocks.entries(&mut entries[block_start..loop_start]);
                loopdev::entries(&mut entries[loop_start..ramdisk_start]);
                ramdisk::entries(
                    &mut entries[ramdisk_start..boot_slot],
                    self.blocks.has_primary_part2(),
                );
            }
        }
        if self.vm_memory.is_some() {
            if parent == ext4::ROOT {
                entries[boot_slot] = Some((procfs::BOOT, 4, b"boot"));
                entries[sys_slot] = Some((procfs::SYSFS_ROOT, 4, b"sys"));
                if self.modules_parent == Some(procfs::LIB_DIR) {
                    entries[modules_slot] = Some((procfs::LIB_DIR, 4, b"lib"));
                }
            }
            if self.modules_parent == Some(parent) && parent != procfs::LIB_DIR {
                entries[modules_slot] = Some((procfs::LIB_MODULES, 4, b"modules"));
            }
        }
        for (slot, file) in self.runtimes.iter().enumerate() {
            if file.is_some_and(|file| file.parent == parent) {
                entries[rtc::DEVICE_SLOTS + slot] =
                    Some((runtime::FIRST_INODE + slot as u32, 8, runtime::NAMES[slot]));
            }
        }
        entries
    }

    fn require(&self, node: Metadata, access: Access, mask: u32) -> Result<()> {
        self.credentials
            .allows(access, node.uid, node.gid, node.mode, mask)
            .then_some(())
            .ok_or(-13)
    }

    fn search(&self, node: Metadata, access: Access) -> Result<()> {
        if !node.is_directory() {
            return Err(ENOTDIR);
        }
        self.require(node, access, 1)
    }

    fn resolve<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        base: PathRef,
        path: &str,
        follow: bool,
    ) -> Result<Located> {
        self.resolve_entry(
            fs,
            base,
            path,
            follow,
            ResolveOptions::NONE,
            None,
            None,
            None,
        )
    }

    pub(crate) fn exec_identity<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        path: &str,
    ) -> Result<ExecIdentity> {
        self.exec_target(fs, (AT_FDCWD as usize, 0), path)
            .map(|(_, id)| id)
    }

    /// Resolve and read the same object. In particular, do not reopen an
    /// AT_EMPTY_PATH file by name after its directory entry has changed.
    pub(crate) fn load_exec_at<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        at: (usize, usize),
        path: &str,
        output: &mut [u8],
        cached: &mut Option<(u32, usize)>,
    ) -> Result<(usize, ExecIdentity)> {
        let (file, identity) = self.exec_target(fs, at, path)?;
        let size = self.copy_exec(fs, file, output, cached)?;
        // An interpreter cannot re-open a script through a closed dirfd.
        if output[..size].starts_with(b"#!")
            && at.0 as isize != AT_FDCWD
            && !path.starts_with('/')
            && self.fd(at.0)?.cloexec()
        {
            return Err(ENOENT);
        }
        Ok((size, identity))
    }

    /// Resolve and load an executable using the multi-slot read-only EXT4
    /// cache packed inside `buffer`, avoiding repeated VirtIO reads when
    /// shell scripts alternate between busybox and test helpers.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) fn load_exec_cached<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        at: (usize, usize),
        path: &str,
        buffer: &mut [u8],
        cache: &mut crate::linux_exec::ExecBufferCache,
    ) -> Result<crate::linux_exec::CachedExec<usize, ExecIdentity>> {
        let (file, identity) = self.exec_target(fs, at, path)?;
        let size = usize::try_from(file.size).map_err(|_| -27isize)?;
        let ro_key = (file.inode <= fs.inode_limit()).then_some((file.inode, size));
        let offset = if let Some((inode, sz)) = ro_key
            && let Some(hit) = cache.find(inode, sz)
        {
            hit
        } else {
            let (off, commit) = cache.prepare_miss(size, buffer.len(), ro_key.is_some())?;
            if self.read_node(fs, file.inode, 0, &mut buffer[off..off + size])? != size {
                return Err(EIO);
            }
            if commit && let Some((inode, sz)) = ro_key {
                cache.commit(inode, sz, off);
            }
            off
        };
        if buffer[offset..offset + size].starts_with(b"#!")
            && at.0 as isize != AT_FDCWD
            && !path.starts_with('/')
            && self.fd(at.0)?.cloexec()
        {
            return Err(ENOENT);
        }
        Ok((offset, size, identity, ro_key))
    }

    fn exec_target<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        (fd, flags): (usize, usize),
        path: &str,
    ) -> Result<(Located, ExecIdentity)> {
        const NOFOLLOW: usize = 0x100;
        const EMPTY_PATH: usize = 0x1000;
        if flags & !(NOFOLLOW | EMPTY_PATH) != 0 {
            return Err(EINVAL);
        }
        let mut identity = ExecIdentity {
            mount: 0,
            fs_id: 0,
            inode: 0,
            entry: None,
            parent: 0,
            name: [0; 255],
            len: 0,
        };
        let meta = if path.is_empty() {
            if flags & EMPTY_PATH == 0 {
                return Err(ENOENT);
            }
            let file = self.fd_metadata(fs, fd)?;
            let name = self.open_names[self.fd(fd)?.slot()];
            identity.parent = name.parent;
            identity.name = name.name;
            identity.len = name.len;
            if file.inode >= FIRST_INODE && file.is_file() {
                let ram = self.ram.borrow();
                let bytes = &name.name[..usize::from(name.len)];
                if ram.child(name.parent, bytes) == Some(file.inode) {
                    identity.entry = ram.entry(name.parent, bytes);
                } else {
                    // A rename or unlink can leave the open name stale.
                    identity.entry = Some(ram.primary_entry(file.inode)?);
                }
            }
            file
        } else {
            let base = self.base(fs, fd, path)?;
            self.resolve_entry(
                fs,
                base,
                path,
                flags & NOFOLLOW == 0,
                ResolveOptions::NONE,
                Some(&mut identity),
                None,
                None,
            )?
        };
        if meta.is_symlink() && flags & NOFOLLOW != 0 {
            return Err(ELOOP);
        }
        if !meta.is_file()
            || self.require(meta.meta, Access::Filesystem, 1).is_err()
            || self.mount_flags(meta.mount) & mount::MS_NOEXEC != 0
        {
            return Err(-13);
        }
        self.check_exec_no_writers(meta.inode)?;
        identity.mount = meta.mount;
        identity.fs_id = self.filesystem_id(meta.inode);
        identity.inode = meta.inode;
        Ok((meta, identity))
    }

    // inode 编号只在所属文件系统内唯一。跨挂载检查执行文件与写入目标
    // 是否相同时，单独比较编号会把两个卷上无关的文件当成同一对象。
    fn file_object_id(&self, inode: u32) -> FileObjectId {
        FileObjectId {
            fs_id: self.filesystem_id(inode),
            inode,
        }
    }

    fn overlay_upper_object_id(&self, inode: u32) -> Option<FileObjectId> {
        if !overlay::contains(inode) {
            return None;
        }
        let upper = self.overlay.borrow().node(inode).ok()?.upper?;
        Some(self.file_object_id(upper))
    }

    fn same_writable_object(
        a: FileObjectId,
        a_upper: Option<FileObjectId>,
        b: FileObjectId,
        b_upper: Option<FileObjectId>,
    ) -> bool {
        a == b
            || a_upper.is_some_and(|upper| upper == b)
            || b_upper.is_some_and(|upper| upper == a)
            || (a_upper.is_some() && a_upper == b_upper)
    }

    /// 执行中的文件可能经合并视图或其上层路径再次被打开。检查写入冲突时
    /// 需同时考虑两种对象身份，单看当前路径会遗漏另一种访问方式。
    pub(super) fn check_exec_write_access(&self, inode: u32) -> Result<()> {
        let target = self.file_object_id(inode);
        let target_upper = self.overlay_upper_object_id(inode);
        if self.proc.keeps_exec(|exe| {
            let exe_id = FileObjectId {
                fs_id: exe.fs_id,
                inode: exe.inode,
            };
            let exe_upper = self.overlay_upper_object_id(exe.inode);
            Self::same_writable_object(target, target_upper, exe_id, exe_upper)
        }) {
            return Err(ETXTBSY);
        }
        Ok(())
    }

    fn check_exec_no_writers(&self, inode: u32) -> Result<()> {
        let target = self.file_object_id(inode);
        let target_upper = self.overlay_upper_object_id(inode);
        let aliases_target = |other| {
            Self::same_writable_object(
                target,
                target_upper,
                self.file_object_id(other),
                self.overlay_upper_object_id(other),
            )
        };
        if self.files[..self.open_end].iter().flatten().any(|file| {
            file.flags & O_PATH == 0
                && matches!(file.flags & 3, 1 | 2)
                && file.device.is_none()
                && matches!(file.object, Object::Node(other) if aliases_target(other))
        }) || self
            .mapping_refs
            .iter()
            .any(|r| r.opened_for_write && aliases_target(r.path.inode))
        {
            return Err(ETXTBSY);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_entry<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        base: PathRef,
        path: &str,
        follow: bool,
        options: ResolveOptions,
        identity: Option<&mut ExecIdentity>,
        magic_target: Option<&mut Option<MagicTarget>>,
        open_name: Option<&mut OpenLookup>,
    ) -> Result<Located> {
        if path.is_empty() {
            return Err(ENOENT);
        }
        if path.len() > MAX_PATH {
            return Err(ENAMETOOLONG);
        }
        let rflags = options.flags;
        let beneath = rflags & RESOLVE_BENEATH != 0;
        let in_root = rflags & RESOLVE_IN_ROOT != 0;
        let no_xdev = rflags & RESOLVE_NO_XDEV != 0;
        let no_symlinks = rflags & RESOLVE_NO_SYMLINKS != 0;
        let no_magic = rflags & RESOLVE_NO_MAGICLINKS != 0;
        let root_inode = if in_root {
            options.anchor
        } else {
            self.paths[self.fs_index].root
        };
        let start_fs = no_xdev.then_some(options.anchor.mount);
        if beneath && path.starts_with('/') {
            return Err(EXDEV);
        }
        let mut pending: Option<[u8; MAX_PATH]> = None;
        let original = path.as_bytes();
        let mut len = original.len();
        let mut parent = if path.starts_with('/') {
            root_inode
        } else {
            base
        };
        let mut parent_meta = None;
        if let Some(expected_fs) = start_fs
            && parent.mount != expected_fs
        {
            return Err(EXDEV);
        }
        let mut cursor = 0;
        let mut links = 0;
        loop {
            let bytes = pending.as_ref().map_or(original, |buffer| &buffer[..len]);
            let end = bytes[cursor..len]
                .iter()
                .position(|&byte| byte == b'/')
                .map_or(len, |index| cursor + index);
            if end == cursor {
                if end == len {
                    let meta = match parent_meta {
                        Some(meta) => meta,
                        None => self.located(fs, parent)?,
                    };
                    return meta.is_directory().then_some(meta).ok_or(ENOTDIR);
                }
                cursor += 1;
                continue;
            }
            let dir = match parent_meta {
                Some(meta) => meta,
                None => self.located(fs, parent)?,
            };
            self.search(dir.meta, options.access)?;
            let name = &bytes[cursor..end];
            if name.len() > 255 {
                return Err(ENAMETOOLONG);
            }
            // 根目录与 BENEATH 锚点对 .. 的处理不同。到达根目录时停留在原处，
            // 试图越过锚点则返回错误。两者相同时仍要检查锚点约束。
            let meta =
                if name == b".." && (parent == root_inode || beneath && parent == options.anchor) {
                    if beneath && parent == options.anchor {
                        return Err(EXDEV);
                    }
                    dir
                } else {
                    match self.walk(fs, parent, name) {
                        Err(ENOENT) => {
                            // Without other mounts, a failed final walk is a
                            // failed lookup in this directory. Leave symlinks,
                            // missing intermediates and openat2 to the full path.
                            if end == len
                                && links == 0
                                && rflags == 0
                                && !self.extra_mounts
                                && parent.inode >= FIRST_INODE
                                && !matches!(name, b"." | b".." | b"")
                                && let Some(out) = open_name
                            {
                                out.missing = Some((dir, cursor));
                            }
                            return Err(ENOENT);
                        }
                        other => other?,
                    }
                };
            if let Some(expected_fs) = start_fs
                && meta.mount != expected_fs
            {
                return Err(EXDEV);
            }
            if meta.is_symlink() && (follow || end < len) {
                if no_symlinks || self.nosymfollow(meta.mount) {
                    return Err(ELOOP);
                }
                links += 1;
                if links > 40 {
                    return Err(ELOOP);
                }
                let is_magic = self.proc.executable(meta.inode).is_some()
                    || procfs::cwd_pid(meta.inode).is_some()
                    || procfs::root_link_pid(meta.inode).is_some()
                    || procfs::ns_mnt_pid(meta.inode).is_some()
                    || procfs::decode_fd_entry(meta.inode).is_some();
                if is_magic {
                    if no_magic {
                        return Err(ELOOP);
                    }
                    if beneath || in_root {
                        return Err(EXDEV);
                    }
                }
                if let Some(exe) = self.proc.executable(meta.inode) {
                    // A proc magic link refers to the held file, even when its
                    // old pathname has been unlinked or now names a new inode.
                    if let Some(expected_fs) = start_fs
                        && exe.mount != expected_fs
                    {
                        return Err(EXDEV);
                    }
                    if end != len {
                        return Err(ENOTDIR);
                    }
                    if let Some(identity) = identity {
                        *identity = exe;
                    }
                    return self.located(
                        fs,
                        PathRef {
                            inode: exe.inode,
                            mount: exe.mount,
                        },
                    );
                }
                if let Some(dir) = self.proc_directory_target(meta.inode)? {
                    if let Some(expected_fs) = start_fs
                        && dir.mount != expected_fs
                    {
                        return Err(EXDEV);
                    }
                    if end == len {
                        return self.located(fs, dir);
                    }
                    parent = dir;
                    parent_meta = None;
                    cursor = end + 1;
                    continue;
                }
                if let Some(ns) = self.proc_ns_mnt_id(meta.inode)? {
                    if end < len {
                        return Err(ENOTDIR);
                    }
                    if let Some(magic) = magic_target {
                        *magic = Some(MagicTarget::NonNode(Object::MountNs(ns)));
                    }
                    return Ok(Located {
                        meta: Metadata {
                            inode: procfs::MNT_NS_INO_BASE + ns,
                            mode: 0o100444,
                            size: 0,
                            uid: 0,
                            gid: 0,
                            rdev: 0,
                            links: 1,
                            blocks: 0,
                            atime: (0, 0),
                            mtime: (0, 0),
                            ctime: (0, 0),
                        },
                        mount: meta.mount,
                    });
                }
                if let Some((table, generation, fd)) = procfs::decode_fd_entry(meta.inode) {
                    let (entry, open) = self.resolve_proc_fd_slot(table, generation, fd)?;
                    match open.object {
                        Object::Node(target) => {
                            if let Some(expected_fs) = start_fs
                                && open.mount != expected_fs
                            {
                                return Err(EXDEV);
                            }
                            if end < len {
                                let target_meta = self.metadata(fs, target)?;
                                if !target_meta.is_directory() {
                                    return Err(ENOTDIR);
                                }
                                parent = PathRef {
                                    inode: target,
                                    mount: open.mount,
                                };
                                parent_meta = Some(Located {
                                    meta: target_meta,
                                    mount: open.mount,
                                });
                                cursor = end + 1;
                                continue;
                            }
                            if let Some(magic) = magic_target {
                                *magic = Some(MagicTarget::Node(entry.slot()));
                            }
                            return self.located(
                                fs,
                                PathRef {
                                    inode: target,
                                    mount: open.mount,
                                },
                            );
                        }
                        Object::Fifo(fifo_end) => {
                            if let Some(expected_fs) = start_fs
                                && open.mount != expected_fs
                            {
                                return Err(EXDEV);
                            }
                            if end < len {
                                return Err(ENOTDIR);
                            }
                            return self.located(
                                fs,
                                PathRef {
                                    inode: fifo_end.inode,
                                    mount: open.mount,
                                },
                            );
                        }
                        other => {
                            if end < len {
                                return Err(ENOTDIR);
                            }
                            if let Some(magic) = magic_target {
                                *magic = Some(MagicTarget::NonNode(other));
                            }
                            return self.fd_metadata_for(fs, entry.slot(), open).map(|meta| {
                                Located {
                                    meta,
                                    mount: open.mount,
                                }
                            });
                        }
                    }
                }
                let rest = len - end;
                let mut target = [0; MAX_PATH];
                // 展开符号链接时保留还没走过的路径后缀。先从总长度上限里扣掉后缀，
                // 再读取目标，避免单独看都合法的两段拼起来超过路径上限。
                let size = self.link_target(fs, meta.meta, &mut target[..MAX_PATH - rest])?;
                let expanded = if let Some(ref mut expanded) = pending {
                    expanded.copy_within(end..len, size);
                    expanded
                } else {
                    let mut expanded = [0; MAX_PATH];
                    expanded[size..size + rest].copy_from_slice(&original[end..len]);
                    pending.insert(expanded)
                };
                expanded[..size].copy_from_slice(&target[..size]);
                len = size + rest;
                cursor = 0;
                if expanded[0] == b'/' {
                    if beneath {
                        return Err(EXDEV);
                    }
                    parent = root_inode;
                    parent_meta = None;
                    if let Some(expected_fs) = start_fs
                        && parent.mount != expected_fs
                    {
                        return Err(EXDEV);
                    }
                } else {
                    parent_meta = Some(dir);
                }
                continue;
            }
            if end == len {
                if let Some(open_name) = open_name {
                    open_name.name = OpenName::from_parts(parent.inode, name);
                }
                if let Some(identity) = identity {
                    identity.mount = meta.mount;
                    identity.inode = meta.inode;
                    identity.entry = if meta.inode >= FIRST_INODE {
                        Some(self.ram_entry(parent.inode, name)?)
                    } else {
                        None
                    };
                    identity.parent = parent.inode;
                    identity.len = name.len() as u8;
                    identity.name[..name.len()].copy_from_slice(name);
                }
                return Ok(meta);
            }
            parent = meta.path();
            parent_meta = Some(meta);
            cursor = end + 1;
        }
    }

    fn parent_and_name<'a, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        path: &'a str,
        directory: bool,
        allow_fat: bool,
    ) -> Result<(Located, &'a [u8])> {
        let (parent, name) = self.path_parent(fs, fd, path, directory)?;
        self.check_mount_write(parent.mount)?;
        self.check_writable_parent(parent.inode, allow_fat)?;
        self.require(parent.meta, Access::Filesystem, 3)?;
        Ok((parent, name))
    }

    fn path_parent<'a, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        path: &'a str,
        directory: bool,
    ) -> Result<(Located, &'a [u8])> {
        if path.is_empty() {
            return Err(ENOENT);
        }
        let base = self.base(fs, fd, path)?;
        if !directory && path.ends_with('/') {
            return Err(EISDIR);
        }
        let trimmed = path.trim_end_matches('/');
        let (parent, name) = trimmed.rsplit_once('/').unwrap_or(("", trimmed));
        let parent = if parent.is_empty() {
            self.located(fs, base)?
        } else {
            self.resolve(fs, base, parent, true)?
        };
        self.search(parent.meta, Access::Filesystem)?;
        if name.is_empty() || matches!(name, "." | "..") {
            return Err(if path.starts_with('/') && name.is_empty() {
                EEXIST
            } else {
                EINVAL
            });
        }
        if name.len() > 255 {
            return Err(ENAMETOOLONG);
        }
        Ok((parent, name.as_bytes()))
    }

    fn check_writable_parent(&self, inode: u32, allow_fat: bool) -> Result<()> {
        if self.is_cgroup(inode) {
            return Err(-1); // only mkdir/rmdir may change the control tree
        }
        self.check_mutable_directory(inode, allow_fat)
    }

    fn check_mutable_directory(&self, inode: u32, allow_fat: bool) -> Result<()> {
        if procfs::is_proc(inode) || inode == rtc::DEV || (!allow_fat && fat::contains(inode)) {
            return Err(EROFS);
        }
        if ext2::contains(inode) {
            if !self.ext2_mount.borrow().writable() {
                return Err(EROFS);
            }
            if self
                .ext2_media()
                .and_then(|mut disk| self.ext2_mount.borrow().fs_flags(&mut disk, inode))
                .unwrap_or(0)
                & ram::FS_IMMUTABLE_FL
                != 0
            {
                return Err(-1); // EPERM
            }
            return Ok(());
        }
        if overlay::contains(inode) {
            return self.overlay_check_writable(inode);
        }
        self.check_tmpfs_writable(inode)?;
        if inode >= FIRST_INODE && self.ram.borrow().is_immutable(inode) {
            return Err(-1); // EPERM
        }
        Ok(())
    }

    #[inline(always)]
    fn statx_record(&self, meta: Located) -> [u8; 256] {
        let (mut attrs, mut mask) = self.statx_attributes(meta.inode);
        const MOUNT_ROOT: u64 = 0x2000;
        if meta.mount != 0 && meta.mount != fs_context::ANON_MOUNT {
            mask |= MOUNT_ROOT;
            if meta.path() == ROOT_PATH
                || meta.inode == procfs::ROOT
                || self.instance_at_root(meta.path()).is_some()
            {
                attrs |= MOUNT_ROOT;
            }
        }
        encode_statx(meta, self.stat_device(meta.inode), attrs, mask)
    }

    // Only RAM inodes are guaranteed not to require device access. Re-read
    // the live inode, mount and flags for every query, including after unlink.
    #[inline(always)]
    fn resident_metadata(&self, fd: usize) -> Option<Located> {
        let file = self.files[self.fd(fd).ok()?.slot()].as_ref()?;
        let Object::Node(inode) = file.object else {
            return None;
        };
        if inode < FIRST_INODE {
            return None;
        }
        Some(Located {
            meta: self.ram.borrow().metadata(inode).ok()?,
            mount: file.mount,
        })
    }

    #[inline(always)]
    pub(crate) fn resident_stat(&self, fd: usize) -> Option<[u8; 128]> {
        let node = self.resident_metadata(fd)?;
        Some(encode_stat(node.meta, self.stat_device(node.inode)))
    }

    #[inline(always)]
    pub(crate) fn resident_statx(&self, fd: usize, flags: usize, mask: usize) -> Option<[u8; 256]> {
        const EMPTY_PATH: usize = 0x1000;
        const NO_AUTOMOUNT: usize = 0x800;
        if flags & !NO_AUTOMOUNT != EMPTY_PATH || mask & 0x8000_0000 != 0 {
            return None;
        }
        Some(self.statx_record(self.resident_metadata(fd)?))
    }

    fn statx_attributes(&self, inode: u32) -> (u64, u64) {
        let real = if overlay::contains(inode) {
            self.overlay_real_inode(inode).unwrap_or(inode)
        } else {
            inode
        };
        if real >= FIRST_INODE {
            let flags = self.ram.borrow().fs_flags(real).unwrap_or(0) as u64;
            (flags & ram::STATX_ATTR_SUPPORTED, ram::STATX_ATTR_SUPPORTED)
        } else if ext2::contains(real) {
            let flags = self
                .ext2_media()
                .and_then(|mut disk| self.ext2_mount.borrow().fs_flags(&mut disk, real))
                .unwrap_or(0) as u64;
            (flags & ram::STATX_ATTR_SUPPORTED, ram::STATX_ATTR_SUPPORTED)
        } else {
            (0, 0)
        }
    }

    fn ram_entry(&self, parent: u32, name: &[u8]) -> Result<ram::Entry> {
        self.ram.borrow().entry(parent, name).ok_or(ENOENT)
    }

    fn collect_dentry(&mut self, entry: Option<ram::Entry>, inode: u32) {
        if let Some(entry) = entry.filter(|e| e.is_alias() && !self.proc.keeps_dentry(*e)) {
            let parent = self.ram.borrow_mut().collect_alias(entry);
            if let Some(parent) = parent {
                self.collect(parent);
            }
        }
        self.collect(inode);
    }

    fn collect(&mut self, mut inode: u32) {
        if overlay::contains(inode) {
            self.collect_overlay(inode);
            return;
        }
        if ext2::contains(inode) {
            let busy = self.proc.keeps_image(|image| image == inode)
                || self
                    .paths
                    .iter()
                    .any(|p| p.users != 0 && (p.cwd.inode == inode || p.root.inode == inode))
                || self.files[..self.open_end]
                    .iter()
                    .flatten()
                    .any(|file| file.object.inode() == Some(inode))
                || self.mapping_refs.iter().any(|r| r.path.inode == inode)
                || self.pipes.has_fifo(|owner| owner == inode)
                || self.loops.uses_inode(inode)
                || self.overlay_uses_inode(inode);
            if !busy
                && self.ext2_mount.borrow().writable()
                && let Ok(mut disk) = self.ext2_media()
            {
                let _ = self
                    .ext2_mount
                    .borrow_mut()
                    .reclaim_inode(&mut disk, inode, 0);
            }
            return;
        }
        while inode >= FIRST_INODE
            && self.ram.borrow().unlinked(inode)
            && !self.proc.keeps_image(|image| image == inode)
            // Only directories can be a process root or cwd. Check each
            // ancestor independently when reclaiming a detached subtree.
            && !(self.ram.borrow().is_directory(inode)
                && self.paths.iter()
                    .any(|p| p.users != 0 && (p.cwd.inode == inode || p.root.inode == inode)))
            && !self.files[..self.open_end]
                .iter()
                .flatten()
                .any(|file| file.object.inode() == Some(inode))
            && !self.pipes.has_fifo(|owner| owner == inode)
            && !self.loops.uses_inode(inode)
        {
            let Some(parent) = self.ram.borrow_mut().collect(inode) else {
                break;
            };
            inode = parent;
        }
    }

    fn owns_or_capable(&self, uid: u32) -> bool {
        self.credentials.uid.fs == uid
            || self
                .credentials
                .capable(crate::linux_credentials::CAP_FOWNER)
    }

    fn in_group(&self, gid: u32) -> bool {
        self.credentials.gid.fs == gid || self.credentials.groups().binary_search(&gid).is_ok()
    }

    fn creation(&self, parent: Metadata, mut mode: u16) -> (u16, u32) {
        let mut gid = self.credentials.gid.fs;
        if parent.mode & 0o2000 != 0 {
            gid = parent.gid;
            if mode & 0o170000 == 0o040000 {
                mode |= 0o2000;
            }
        }
        if mode & 0o170000 != 0o040000
            && mode & 0o010 != 0
            && !self.in_group(gid)
            && !self
                .credentials
                .capable(crate::linux_credentials::CAP_FSETID)
        {
            mode &= !0o2000;
        }
        (mode & !self.paths[self.fs_index].umask, gid)
    }

    fn assign_owner(&self, inode: u32, gid: u32) {
        let inode = if overlay::contains(inode) {
            self.overlay_real_inode(inode)
                .expect("fresh overlay upper inode")
        } else {
            inode
        };
        if ext2::contains(inode) {
            if let Ok(mut disk) = self.ext2_media() {
                let _ = self.ext2_mount.borrow_mut().chown(
                    &mut disk,
                    inode,
                    self.credentials.uid.fs,
                    gid,
                    0,
                );
            }
            return;
        }
        let mut ram = self.ram.borrow_mut();
        ram.initialize_owner(inode, self.credentials.uid.fs, gid);
        #[cfg(any(test, feature = "ltp-job-groups"))]
        if let job_tmp::Scratch::Directory {
            root, generation, ..
        } = self.processes[self.active].scratch
        {
            ram.stamp_scratch(inode, root, generation);
        }
    }

    fn mkdir<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        ptr: usize,
        mode: u16,
    ) -> Result<usize> {
        let mut buffer = [0; MAX_PATH];
        let path = U::path(ptr, &mut buffer)?;
        let (parent, name) = self.path_parent(fs, fd, path, true)?;
        self.check_mount_write(parent.mount)?;
        self.check_mutable_directory(parent.inode, true)?;
        self.require(parent.meta, Access::Filesystem, 3)?;
        let parent = parent.inode;
        match self.lookup(fs, parent, name) {
            Ok(_) => Err(EEXIST),
            Err(ENOENT) => {
                if fat::contains(parent) {
                    let inode = self.mount.borrow_mut().mkdir(
                        &mut self.fat_media()?,
                        parent,
                        name,
                        U::realtime().map(|t| t.0),
                    )?;
                    self.notify_node_event(
                        inode,
                        parent,
                        Some(name),
                        inotify::IN_CREATE,
                        0,
                        true,
                        false,
                    );
                    return Ok(0);
                }
                if ext2::contains(parent) {
                    let (mode, gid) =
                        self.creation(self.metadata(fs, parent)?, 0o040000 | mode & 0o1777);
                    let inode = self.ext2_mount.borrow_mut().mkdir(
                        &mut self.ext2_media()?,
                        parent,
                        name,
                        mode,
                        self.credentials.uid.fs,
                        gid,
                        U::realtime().map_or(0, |t| t.0),
                    )?;
                    self.notify_node_event(
                        inode,
                        parent,
                        Some(name),
                        inotify::IN_CREATE,
                        0,
                        true,
                        false,
                    );
                    return Ok(0);
                }
                let (mode, gid) =
                    self.creation(self.metadata(fs, parent)?, 0o040000 | mode & 0o1777);
                let inode = if overlay::contains(parent) {
                    self.overlay_mkdir(fs, parent, name, mode, U::realtime())?
                } else if self.is_cgroup(parent) {
                    self.cgroup_mkdir(parent, name, mode, gid, U::realtime())?
                } else {
                    self.ram
                        .borrow_mut()
                        .add(parent, name, mode, U::realtime())?
                };
                self.assign_owner(inode, gid);
                self.notify_node_event(
                    inode,
                    parent,
                    Some(name),
                    inotify::IN_CREATE,
                    0,
                    true,
                    false,
                );
                Ok(0)
            }
            Err(error) => Err(error),
        }
    }

    fn symlink_at<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        target: usize,
        dirfd: usize,
        link: usize,
    ) -> Result<usize> {
        let mut target_buf = [0; MAX_PATH];
        let target = U::path(target, &mut target_buf)?;
        let mut name_buf = [0; MAX_PATH];
        let path = U::path(link, &mut name_buf)?;
        if target.is_empty() || path.is_empty() {
            return Err(ENOENT);
        }
        let (parent, name) = self.parent_and_name(fs, dirfd, path, true, true)?;
        let parent = parent.inode;
        if fat::contains(parent) {
            return Err(if self.mount.borrow().writable() {
                -1 // EPERM: Linux VFAT rejects symlinks with EPERM.
            } else {
                EROFS
            });
        }
        match self.lookup(fs, parent, name) {
            Ok(_) => return Err(EEXIST),
            Err(ENOENT) if path.ends_with('/') => return Err(ENOENT),
            Err(ENOENT) => (),
            Err(error) => return Err(error),
        }
        let (_, gid) = self.creation(self.metadata(fs, parent)?, 0o120777);
        if ext2::contains(parent) {
            let inode = self.ext2_mount.borrow_mut().symlink(
                &mut self.ext2_media()?,
                parent,
                name,
                target.as_bytes(),
                self.credentials.uid.fs,
                gid,
                U::realtime().map_or(0, |t| t.0),
            )?;
            self.notify_node_event(
                inode,
                parent,
                Some(name),
                inotify::IN_CREATE,
                0,
                false,
                false,
            );
            return Ok(0);
        }
        if overlay::contains(parent) {
            let inode = self.overlay_symlink(fs, parent, name, target, U::realtime())?;
            self.assign_owner(inode, gid);
            self.notify_node_event(
                inode,
                parent,
                Some(name),
                inotify::IN_CREATE,
                0,
                false,
                false,
            );
            return Ok(0);
        }
        self.add_symlink_at_time(parent, name, target, U::realtime())?;
        let inode = self.ram.borrow().child(parent, name).ok_or(ENOENT)?;
        self.assign_owner(inode, gid);
        Ok(0)
    }

    fn add_symlink(&mut self, parent: u32, name: &[u8], target: &str) -> Result<usize> {
        self.add_symlink_at_time(parent, name, target, None)
    }

    fn add_symlink_at_time(
        &mut self,
        parent: u32,
        name: &[u8],
        target: &str,
        now: Option<(i64, u32)>,
    ) -> Result<usize> {
        let inode = self.ram.borrow_mut().add(parent, name, 0o120777, now)?;
        // Store the literal target. Relative paths resolve from the link's own
        // directory and a currently missing target is valid.
        let written = self.ram.borrow_mut().write(inode, 0, target.as_bytes());
        if let Err(error) = written {
            self.ram.borrow_mut().detach(ram::Entry::node(inode))?;
            self.collect(inode);
            return Err(error);
        }
        self.notify_node_event(
            inode,
            parent,
            Some(name),
            inotify::IN_CREATE,
            0,
            false,
            false,
        );
        Ok(0)
    }

    fn check_sticky(&self, parent: Metadata, victim: Metadata) -> Result<()> {
        self.check_sticky_owner(&parent, victim.uid)
    }

    fn check_sticky_owner(&self, parent: &Metadata, uid: u32) -> Result<()> {
        if parent.mode & 0o1000 != 0
            && self.credentials.uid.fs != parent.uid
            && !self.owns_or_capable(uid)
        {
            return Err(-1);
        }
        Ok(())
    }

    fn unlink<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        ptr: usize,
        flags: usize,
    ) -> Result<usize> {
        const AT_REMOVEDIR: usize = 0x200;
        if flags & !AT_REMOVEDIR != 0 {
            return Err(EINVAL);
        }
        with_user_path::<U, _, isize>(ptr, |path| {
            self.unlink_path::<U, R>(fs, fd, path, flags == AT_REMOVEDIR)
        })
    }

    fn unlink_path<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        path: &str,
        directory: bool,
    ) -> Result<usize> {
        let (parent, name) = self.path_parent(fs, fd, path, directory)?;
        self.check_mount_write(parent.mount)?;
        self.check_mutable_directory(parent.inode, true)?;
        self.require(parent.meta, Access::Filesystem, 3)?;
        let parent_meta = parent.meta;
        let parent = parent.inode;
        if overlay::contains(parent) {
            self.overlay_unlink(fs, parent, name, directory, U::realtime())?;
            return Ok(0);
        }
        let meta = self.lookup(fs, parent, name)?;
        if meta.is_directory() != directory {
            return Err(if directory { ENOTDIR } else { EISDIR });
        }
        self.check_sticky(parent_meta, meta)?;
        self.check_unmounted(meta.inode)?;
        if fat::contains(meta.inode) {
            // 这里删除的是 FAT 目录中的名字。如果仍有人打开该节点，后端还要
            // 为现有描述符保留数据，最后一次关闭再完成回收。
            let keep = self.files[..self.open_end]
                .iter()
                .flatten()
                .any(|f| f.object.inode() == Some(meta.inode));
            self.mount.borrow_mut().unlink(
                &mut self.fat_media()?,
                parent,
                meta.inode,
                directory,
                keep,
            )?;
            self.notify_node_event(
                meta.inode,
                parent,
                Some(name),
                inotify::IN_DELETE,
                0,
                directory,
                false,
            );
            if !keep {
                self.notify_delete_self(meta.inode, directory);
            }
            return Ok(0);
        }
        if ext2::contains(meta.inode) {
            {
                let mut disk = self.ext2_media()?;
                let ext2 = self.ext2_mount.borrow();
                let child_flags = ext2.fs_flags(&mut disk, meta.inode).unwrap_or(0);
                let parent_flags = ext2.fs_flags(&mut disk, parent).unwrap_or(0);
                if child_flags & (ram::FS_IMMUTABLE_FL | ram::FS_APPEND_FL) != 0
                    || parent_flags & ram::FS_APPEND_FL != 0
                {
                    return Err(-1); // EPERM
                }
            }
            let now = U::realtime().map_or(0, |t| t.0);
            let (_, zero) = if directory {
                self.ext2_mount
                    .borrow_mut()
                    .rmdir(&mut self.ext2_media()?, parent, name, now)?
            } else {
                self.ext2_mount
                    .borrow_mut()
                    .unlink(&mut self.ext2_media()?, parent, name, now)?
            };
            self.notify_node_event(
                meta.inode,
                parent,
                Some(name),
                inotify::IN_DELETE,
                0,
                directory,
                false,
            );
            if !directory {
                self.notify_node_event(meta.inode, 0, None, inotify::IN_ATTRIB, 0, false, false);
            }
            if zero {
                for r in &mut self.mapping_refs {
                    if r.path.inode == meta.inode {
                        r.deleted = true;
                    }
                }
                self.notify_delete_self(meta.inode, directory);
            }
            self.collect(meta.inode);
            return Ok(0);
        }
        if meta.inode < FIRST_INODE {
            return Err(EROFS);
        }
        {
            let ram = self.ram.borrow();
            if ram.is_immutable(meta.inode)
                || ram.is_append(meta.inode)
                || (parent >= FIRST_INODE && ram.is_append(parent))
            {
                return Err(-1); // EPERM
            }
        }
        if self.is_cgroup(parent) {
            if !directory {
                return Err(-1);
            }
            self.cgroup_rmdir(meta.inode)?;
        }
        if directory && self.ram.borrow().children(meta.inode, 0).next().is_some() {
            return Err(ENOTEMPTY);
        }
        let now = U::realtime();
        let found = self
            .ram
            .borrow()
            .find(ram::ChildName::new(parent, name))
            .ok_or(ENOENT)?;
        self.detach_ram(parent, name, meta.inode, meta.is_directory(), found, now)
    }

    fn detach_ram(
        &mut self,
        parent: u32,
        name: &[u8],
        inode: u32,
        directory: bool,
        found: ram::Found,
        now: Option<(i64, u32)>,
    ) -> Result<usize> {
        let entry = found.entry;
        {
            let mut ram = self.ram.borrow_mut();
            ram.detach_found(found)?;
            ram.touch_times(parent, true, true, now);
        }
        if !self.inotifies.has_watches()
            && !self.fanotifies.has_marks()
            && !self.dnotifies.has_watches()
        {
            self.collect_dentry(Some(entry), inode);
            return Ok(0);
        }
        self.notify_node_event(
            inode,
            parent,
            Some(name),
            inotify::IN_DELETE,
            0,
            directory,
            false,
        );
        if !directory {
            // A link-count change addresses the inode watch, without a name.
            self.notify_node_event(inode, 0, None, inotify::IN_ATTRIB, 0, false, false);
        }
        let remaining_links = self.ram.borrow().metadata(inode).map_or(0, |m| m.links);
        if remaining_links == 0 {
            self.notify_delete_self(inode, directory);
        }
        self.collect_dentry(Some(entry), inode);
        Ok(0)
    }

    fn truncate_path<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        ptr: usize,
        size: i64,
    ) -> IoResult {
        if size < 0 {
            return Err(EINVAL.into());
        }
        let meta = self.metadata_at::<U, R>(fs, AT_FDCWD as usize, ptr, 0)?;
        if !meta.is_file() {
            return Err((if meta.is_directory() { EISDIR } else { EINVAL }).into());
        }
        self.check_mount_write(meta.mount)?;
        self.require(meta.meta, Access::Filesystem, 2)?;
        self.check_exec_write_access(meta.inode)?;
        self.break_lease::<U>(meta.inode, true, false)?;
        self.resize_node::<U, R>(fs, meta.inode, size as u64)?;
        Ok(0)
    }

    #[cfg(any(test, target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) fn take_file_truncation(&mut self) -> Option<(u64, usize)> {
        self.file_truncation.take()
    }

    fn truncate_file<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        size: i64,
    ) -> Result<usize> {
        let (_, file) = self.open_file(fd)?;
        let Object::Node(inode) = file.object else {
            return Err(EINVAL);
        };
        if size < 0 || file.flags & 3 == 0 || file.device.is_some() {
            return Err(EINVAL);
        }
        self.check_mount_write(file.mount)?;
        self.check_exec_write_access(inode)?;
        self.resize_node::<U, R>(fs, inode, size as u64)?;
        Ok(0)
    }

    fn fsize_error(&mut self) -> isize {
        self.fsize_exceeded = true;
        -27 // EFBIG
    }

    fn bounded_write<U: User>(&mut self, position: u64, len: usize) -> Result<usize> {
        let available = (U::fsize_limit() as u64).saturating_sub(position);
        if len != 0 && available == 0 {
            return Err(self.fsize_error());
        }
        Ok(len.min(available as usize))
    }

    fn resize_node<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
        size: u64,
    ) -> Result<()> {
        self.check_tmpfs_writable(inode)?;
        if self.is_cgroup(inode) {
            return Err(EINVAL);
        }
        // Lowering a limit below the current size must still allow shrinking.
        if size > U::fsize_limit() as u64 && size > self.metadata(fs, inode)?.size {
            return Err(self.fsize_error());
        }
        if fat::contains(inode) {
            self.mount.borrow_mut().resize(
                &mut self.fat_media()?,
                inode,
                size,
                U::realtime().map(|time| time.0),
            )?;
            self.notify_node_event(inode, 0, None, inotify::IN_MODIFY, 0, false, false);
            Ok(())
        } else if ext2::contains(inode) {
            {
                let mut disk = self.ext2_media()?;
                let flags = self
                    .ext2_mount
                    .borrow()
                    .fs_flags(&mut disk, inode)
                    .unwrap_or(0);
                if flags & (ram::FS_IMMUTABLE_FL | ram::FS_APPEND_FL) != 0 {
                    return Err(-1); // EPERM
                }
            }
            self.ext2_mount.borrow_mut().truncate(
                &mut self.ext2_media()?,
                inode,
                size,
                U::realtime().map_or(0, |time| time.0),
            )?;
            self.notify_node_event(inode, 0, None, inotify::IN_MODIFY, 0, false, false);
            Ok(())
        } else if overlay::contains(inode) {
            self.file_truncation = self.overlay_truncate(fs, inode, size, U::realtime())?;
            self.notify_ram_inode(inode, inotify::IN_MODIFY, false);
            Ok(())
        } else if inode < FIRST_INODE {
            Err(EROFS)
        } else {
            // Exactly one inode can be resized by a syscall. Both runners
            // consume this event before running user code or another syscall.
            let mut ram = self.ram.borrow_mut();
            self.file_truncation = ram.truncate(inode, size)?;
            ram.touch_times(inode, true, true, U::realtime());
            drop(ram);
            self.notify_ram_inode(inode, inotify::IN_MODIFY, false);
            Ok(())
        }
    }

    fn fallocate<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        mode: u32,
        offset: i64,
        size: i64,
    ) -> Result<usize> {
        const KEEP_SIZE: u32 = 0x01;
        const PUNCH_HOLE: u32 = 0x02;
        const COLLAPSE_RANGE: u32 = 0x08;
        const ZERO_RANGE: u32 = 0x10;
        const INSERT_RANGE: u32 = 0x20;
        const UNSHARE_RANGE: u32 = 0x40;
        const KNOWN: u32 =
            KEEP_SIZE | PUNCH_HOLE | COLLAPSE_RANGE | ZERO_RANGE | INSERT_RANGE | UNSHARE_RANGE;
        let (_, file) = self.open_file(fd)?;
        if offset < 0 || size <= 0 {
            return Err(EINVAL);
        }
        if mode & !KNOWN != 0 {
            return Err(-95); // EOPNOTSUPP
        }
        let op = if mode & PUNCH_HOLE != 0 {
            if mode & KEEP_SIZE == 0 {
                return Err(-95); // EOPNOTSUPP
            }
            if mode & !(PUNCH_HOLE | KEEP_SIZE) != 0 {
                return Err(EINVAL);
            }
            ram::FallocateMode::PunchHole
        } else if mode & COLLAPSE_RANGE != 0 {
            if mode != COLLAPSE_RANGE {
                return Err(EINVAL);
            }
            ram::FallocateMode::CollapseRange
        } else if mode & INSERT_RANGE != 0 {
            if mode != INSERT_RANGE {
                return Err(EINVAL);
            }
            ram::FallocateMode::InsertRange
        } else if mode & ZERO_RANGE != 0 {
            if mode & !(ZERO_RANGE | KEEP_SIZE) != 0 {
                return Err(EINVAL);
            }
            ram::FallocateMode::ZeroRange {
                keep_size: mode & KEEP_SIZE != 0,
            }
        } else if mode & UNSHARE_RANGE != 0 {
            if mode & !(UNSHARE_RANGE | KEEP_SIZE) != 0 {
                return Err(EINVAL);
            }
            ram::FallocateMode::Allocate {
                keep_size: mode & KEEP_SIZE != 0,
            }
        } else {
            ram::FallocateMode::Allocate {
                keep_size: mode & KEEP_SIZE != 0,
            }
        };
        if file.flags & O_PATH != 0 || file.flags & 3 == 0 {
            return Err(EBADF);
        }
        let Object::Node(inode) = file.object else {
            return Err(
                if matches!(file.object, Object::PipeWrite(_) | Object::Fifo(_)) {
                    -29
                } else {
                    ENODEV
                },
            );
        };
        let meta = self.metadata(fs, inode)?;
        if !meta.is_file() {
            return Err(if meta.is_directory() { EISDIR } else { ENODEV });
        }
        self.check_mount_write(file.mount)?;
        if self.is_cgroup(inode) {
            return Err(-95);
        }
        if mode & (KEEP_SIZE | COLLAPSE_RANGE) == 0 {
            let start = if mode == INSERT_RANGE {
                meta.size
            } else {
                offset as u64
            };
            let new_size = start.checked_add(size as u64).ok_or(-27isize)?;
            if new_size > meta.size && new_size > U::fsize_limit() as u64 {
                return Err(self.fsize_error());
            }
        }
        if ext2::contains(inode) {
            if !self.ext2_mount.borrow().writable() {
                return Err(EROFS);
            }
            return Err(-95); // EOPNOTSUPP: Linux ext2 does not support fallocate.
        }
        if overlay::contains(inode) {
            let end = offset.checked_add(size).ok_or(-27isize)?;
            self.file_truncation =
                self.overlay_fallocate(fs, inode, offset as u64..end as u64, op, U::realtime())?;
            return Ok(0);
        }
        if fat::contains(inode) {
            if !self.mount.borrow().writable() {
                return Err(EROFS);
            }
            return Err(-95); // EOPNOTSUPP: Linux VFAT does not support fallocate.
        }
        if inode < FIRST_INODE {
            return Err(EROFS);
        }
        self.check_tmpfs_writable(inode)?;
        let end = offset.checked_add(size).ok_or(-27isize)?;
        let budget = self.logical_fallocate_budget();
        self.file_truncation = self.ram.borrow_mut().fallocate(
            inode,
            offset as u64..end as u64,
            op,
            U::realtime(),
            budget,
        )?;
        Ok(0)
    }

    #[allow(clippy::too_many_arguments)]
    fn open<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        dirfd: usize,
        pointer: usize,
        flags: usize,
        mode: u16,
        tid: usize,
    ) -> IoResult {
        self.open_impl::<U, R>(fs, dirfd, pointer, flags, mode, 0, tid)
    }

    // 先按用户提供的结构长度读取 open_how，再把解析约束带入路径查找。
    // 路径约束影响每一步遍历，不能等最终 inode 确定后再反推经过的目录。
    fn openat2<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        dirfd: usize,
        pointer: usize,
        how_ptr: usize,
        size: usize,
        tid: usize,
    ) -> IoResult {
        if size < 24 {
            return Err(EINVAL.into());
        }
        let mut raw = [0u8; 24];
        U::load(how_ptr, &mut raw)?;
        if size > 24 {
            let mut extra = size - 24;
            let mut off = 24usize;
            let mut buf = [0u8; 64];
            while extra > 0 {
                let chunk = extra.min(buf.len());
                let addr = how_ptr.checked_add(off).ok_or(EFAULT)?;
                U::load(addr, &mut buf[..chunk])?;
                if buf[..chunk].iter().any(|&b| b != 0) {
                    return Err(E2BIG.into());
                }
                off += chunk;
                extra -= chunk;
            }
        }
        let flags_u64 = u64::from_le_bytes(raw[0..8].try_into().unwrap());
        let mode_u64 = u64::from_le_bytes(raw[8..16].try_into().unwrap());
        let resolve = u64::from_le_bytes(raw[16..24].try_into().unwrap());
        if resolve & !RESOLVE_KNOWN != 0
            || resolve & (RESOLVE_BENEATH | RESOLVE_IN_ROOT) == (RESOLVE_BENEATH | RESOLVE_IN_ROOT)
        {
            return Err(EINVAL.into());
        }
        let known = Self::known_open_flags() as u64;
        if flags_u64 & !known != 0 {
            return Err(EINVAL.into());
        }
        let flags = flags_u64 as usize;
        if flags & O_PATH != 0 && flags & !(O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC) != 0 {
            return Err(EINVAL.into());
        }
        if flags & (O_CREAT | O_TMPFILE_BIT) != 0 {
            if mode_u64 & !0o7777 != 0 {
                return Err(EINVAL.into());
            }
        } else if mode_u64 != 0 {
            return Err(EINVAL.into());
        }
        if resolve & RESOLVE_CACHED != 0 && flags & (O_CREAT | O_TRUNC | O_TMPFILE_BIT) != 0 {
            return Err(EAGAIN.into());
        }
        self.open_impl::<U, R>(
            fs,
            dirfd as i32 as isize as usize,
            pointer,
            flags,
            mode_u64 as u16,
            resolve,
            tid,
        )
    }

    const fn known_open_flags() -> usize {
        3 | O_CREAT
            | O_EXCL
            | O_NOCTTY
            | O_TRUNC
            | O_APPEND
            | O_NONBLOCK
            | O_DSYNC
            | O_ASYNC
            | O_DIRECT
            | O_DIRECTORY
            | O_NOFOLLOW
            | O_NOATIME
            | O_CLOEXEC
            | O_LARGEFILE
            | O_SYNC
            | O_PATH
            | O_TMPFILE_BIT
    }

    fn dirfd_inode<R: ReadAt>(&self, fs: &mut Ext4<'_, R>, fd: usize) -> Result<PathRef> {
        if fd as isize == AT_FDCWD {
            return Ok(self.paths[self.fs_index].cwd);
        }
        let file = self.open_file(fd)?.1;
        match file.object {
            Object::Node(inode) if self.metadata(fs, inode)?.is_directory() => Ok(PathRef {
                inode,
                mount: file.mount,
            }),
            _ => Err(ENOTDIR),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn open_impl<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        dirfd: usize,
        pointer: usize,
        flags: usize,
        mode: u16,
        resolve: u64,
        tid: usize,
    ) -> IoResult {
        let known = Self::known_open_flags();
        if flags & !known != 0
            || (flags & O_PATH == 0 && flags & 3 == 3)
            || flags & (O_DIRECTORY | O_CREAT) == O_DIRECTORY | O_CREAT
        {
            return Err(EINVAL.into());
        }
        let path_only = flags & O_PATH != 0;
        let tmpfile = !path_only && flags & O_TMPFILE_BIT != 0;
        if tmpfile
            && (flags & O_TMPFILE != O_TMPFILE
                || flags & O_CREAT != 0
                || !matches!(flags & 3, 1 | 2))
        {
            return Err(EINVAL.into());
        }
        with_user_path::<U, _, IoError>(pointer, |path| {
            self.open_path::<U, R>(fs, dirfd, path, flags, mode, resolve, tid)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn open_path<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        dirfd: usize,
        path: &str,
        flags: usize,
        mode: u16,
        resolve: u64,
        tid: usize,
    ) -> IoResult {
        let path_only = flags & O_PATH != 0;
        let tmpfile = !path_only && flags & O_TMPFILE_BIT != 0;
        let base = if resolve & RESOLVE_IN_ROOT != 0 {
            self.dirfd_inode(fs, dirfd)?
        } else {
            self.base(fs, dirfd, path)?
        };
        let options = ResolveOptions {
            flags: resolve,
            anchor: base,
            access: Access::Filesystem,
        };
        if tmpfile {
            let fd = self.next_open_fd::<U>()?;
            let dir = self.resolve_entry(fs, base, path, true, options, None, None, None)?;
            if !dir.is_directory() {
                return Err(ENOTDIR.into());
            }
            if procfs::is_proc(dir.inode) || fat::contains(dir.inode) || dir.inode == rtc::DEV {
                return Err((-95).into()); // EOPNOTSUPP
            }
            self.check_mount_write(dir.mount)?;
            self.check_tmpfs_writable(dir.inode)?;
            if self.is_cgroup(dir.inode) {
                return Err((-95).into());
            }
            self.require(dir.meta, Access::Filesystem, 3)?;
            let (mode, gid) = self.creation(dir.meta, mode & 0o7777);
            let inode = if ext2::contains(dir.inode) {
                if !self.ext2_mount.borrow().writable() {
                    return Err(EROFS.into());
                }
                self.ext2_mount.borrow_mut().create_tmpfile(
                    &mut self.ext2_media()?,
                    dir.inode,
                    mode,
                    self.credentials.uid.fs,
                    gid,
                    U::realtime().map_or(0, |t| t.0),
                )?
            } else {
                let parent = if overlay::contains(dir.inode) {
                    self.overlay_ensure_upper_dir(fs, dir.inode, U::realtime())?
                } else {
                    dir.inode
                };
                let inode = if ext2::contains(parent) {
                    self.ext2_mount.borrow_mut().create_tmpfile(
                        &mut self.ext2_media()?,
                        parent,
                        mode,
                        self.credentials.uid.fs,
                        gid,
                        U::realtime().map_or(0, |t| t.0),
                    )?
                } else {
                    let inode = self.ram.borrow_mut().add_tmpfile(
                        parent,
                        mode,
                        flags & O_EXCL == 0,
                        U::realtime(),
                    )?;
                    self.assign_owner(inode, gid);
                    inode
                };
                if overlay::contains(dir.inode) {
                    self.overlay_tmpfile(dir.inode, inode)?
                } else {
                    inode
                }
            };
            let status = flags & !(O_CREAT | O_EXCL | O_TRUNC);
            let slot = self.install(fd, Object::Node(inode), status);
            let open = self.files[slot].as_mut().unwrap();
            open.mount = dir.mount;
            open.regular_seek = true;
            return Ok(fd);
        }
        let exclusive = !path_only && flags & (O_CREAT | O_EXCL) == O_CREAT | O_EXCL;
        let follow = flags & O_NOFOLLOW == 0 && !exclusive;
        let fd = self.next_open_fd::<U>()?;
        let mut magic_target = None;
        let mut found = OpenLookup::EMPTY;
        let result = self.resolve_entry(
            fs,
            base,
            path,
            follow,
            options,
            None,
            Some(&mut magic_target),
            Some(&mut found),
        );
        let mut resolved_name = found.name;
        let (file, created) = match result {
            Ok(_) if exclusive => return Err(EEXIST.into()),
            Ok(file) => (file, false),
            Err(ENOENT) if !path_only && flags & O_CREAT != 0 && !path.is_empty() => {
                let (parent, name) = if let Some((dir, start)) = found.missing {
                    self.check_mount_write(dir.mount)?;
                    self.check_writable_parent(dir.inode, true)?;
                    self.require(dir.meta, Access::Filesystem, 3)?;
                    (dir, &path.as_bytes()[start..])
                } else if resolve == 0 {
                    self.parent_and_name(fs, dirfd, path, false, true)?
                } else {
                    if path.ends_with('/') {
                        return Err(EISDIR.into());
                    }
                    let trimmed = path.trim_end_matches('/');
                    let (parent_path, name) = trimmed.rsplit_once('/').unwrap_or(("", trimmed));
                    let parent_meta = if parent_path.is_empty() {
                        self.located(fs, base)?
                    } else {
                        self.resolve_entry(fs, base, parent_path, true, options, None, None, None)?
                    };
                    if !parent_meta.is_directory() {
                        return Err(ENOTDIR.into());
                    }
                    if name.is_empty() || matches!(name, "." | "..") {
                        return Err(if path.starts_with('/') && name.is_empty() {
                            EEXIST.into()
                        } else {
                            EINVAL.into()
                        });
                    }
                    if name.len() > 255 {
                        return Err(ENAMETOOLONG.into());
                    }
                    self.check_mount_write(parent_meta.mount)?;
                    self.require(parent_meta.meta, Access::Filesystem, 3)?;
                    self.check_writable_parent(parent_meta.inode, true)?;
                    (parent_meta, name.as_bytes())
                };
                let mount = parent.mount;
                let dir = parent.meta;
                let parent = parent.inode;
                // A dangling lower symlink may resolve to another parent. This
                // profile does not create through it; it never shadows the link.
                if found.missing.is_none() {
                    match self.lookup(fs, parent, name) {
                        Ok(_) => return Err(ENOENT.into()),
                        Err(ENOENT) => (),
                        Err(error) => return Err(error.into()),
                    }
                }
                let inode = if fat::contains(parent) {
                    self.mount
                        .borrow_mut()
                        .create(&mut self.fat_media()?, parent, name)?
                } else if ext2::contains(parent) {
                    let (mode, gid) = self.creation(dir, 0o100000 | mode & 0o7777);
                    self.ext2_mount.borrow_mut().create_file(
                        &mut self.ext2_media()?,
                        parent,
                        name,
                        mode,
                        self.credentials.uid.fs,
                        gid,
                        U::realtime().map_or(0, |t| t.0),
                    )?
                } else if overlay::contains(parent) {
                    let (mode, gid) = self.creation(dir, 0o100000 | mode & 0o7777);
                    let inode = self.overlay_create_file(fs, parent, name, mode, U::realtime())?;
                    self.assign_owner(inode, gid);
                    inode
                } else {
                    self.create_ram(dir, ram::ChildName::new(parent, name), mode, U::realtime())?
                };
                resolved_name = OpenName::from_parts(parent, name);
                (
                    Located {
                        meta: self.metadata(fs, inode)?,
                        mount,
                    },
                    true,
                )
            }
            Err(error) => return Err(error.into()),
        };
        if let Some(MagicTarget::NonNode(object)) = magic_target {
            if flags & O_DIRECTORY != 0 {
                return Err(ENOTDIR.into());
            }
            let status = if path_only {
                flags & (O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
            } else {
                flags & !(O_CREAT | O_EXCL | O_TRUNC)
            };
            let target = match object {
                Object::PipeRead(q) | Object::PipeWrite(q) => {
                    let reader = if path_only {
                        matches!(object, Object::PipeRead(_))
                    } else {
                        match flags & 3 {
                            0 => true,
                            1 => false,
                            _ => matches!(object, Object::PipeRead(_)),
                        }
                    };
                    self.pipes.reopen(q, reader);
                    if reader {
                        Object::PipeRead(q)
                    } else {
                        Object::PipeWrite(q)
                    }
                }
                Object::Stdin | Object::Console => {
                    if !path_only && flags & 3 != 0 {
                        Object::Console
                    } else if path_only {
                        object
                    } else {
                        Object::Stdin
                    }
                }
                Object::MountNs(ns) => Object::MountNs(ns),
                Object::UnixStream(_)
                | Object::UnixSocket(_)
                | Object::FsContext
                | Object::EventFd(_)
                | Object::Epoll(_)
                | Object::TimerFd(_)
                | Object::Inotify(_)
                | Object::Fanotify(_) => {
                    return Err(ENXIO.into());
                }
                #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
                Object::Socket(_) => return Err(ENXIO.into()),
                Object::Node(_) | Object::Fifo(_) => unreachable!(),
            };
            self.install(fd, target, status);
            return Ok(fd);
        }
        if let Some(MagicTarget::Node(slot)) = magic_target {
            resolved_name = self.open_names[slot];
        }
        if path_only {
            if flags & O_DIRECTORY != 0 && !file.is_directory() {
                return Err(ENOTDIR.into());
            }
            let slot = self.install(
                fd,
                Object::Node(file.inode),
                flags & (O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC),
            );
            self.files[slot].as_mut().unwrap().mount = file.mount;
            self.open_names[slot] = resolved_name;
            return Ok(fd);
        }
        if file.is_symlink() {
            return Err(ELOOP.into());
        }
        if flags & O_DIRECTORY != 0 && !file.is_directory() {
            return Err(ENOTDIR.into());
        }
        if file.is_directory() && flags & (3 | O_TRUNC | O_CREAT) != 0 {
            return Err(EISDIR.into());
        }
        if !created {
            let mut mask = match flags & 3 {
                0 => 4,
                1 => 2,
                _ => 6,
            };
            if flags & O_TRUNC != 0 && file.is_file() {
                mask |= 2;
            }
            self.require(file.meta, Access::Filesystem, mask)?;
            if let Some(pid) = procfs::maps_pid(file.inode)
                && !self.can_read_maps(pid)?
            {
                return Err((-13).into());
            }
            if flags & O_NOATIME != 0 && !self.owns_or_capable(file.uid) {
                return Err((-1).into());
            }
        }
        let status = flags & !(O_CREAT | O_EXCL | O_TRUNC);
        if file.mode & 0o170000 == fifo::S_IFIFO {
            return self.open_fifo(file.path(), fd, status, tid);
        }
        if let Some(number) = file.device() {
            if self.mount_flags(file.mount) & mount::MS_NODEV != 0 {
                return Err((-13).into());
            }
            let device = self.open_device(file.meta, number)?;
            if (self.blocks.path(device).is_some()
                || loopdev::is_loop(device)
                || ramdisk::is_device(device))
                && flags & 3 != 0
                && self.blocks.overlaps_mount(device)
            {
                return Err(EBUSY.into());
            }
            if !rtc::is_memory_device(device)
                && !self.blocks.writable(device)
                && !self.loops.writable(device)
                && !(ramdisk::is_device(device) && self.ramdisk.borrow().writable(device))
                && flags & (3 | O_TRUNC) != 0
            {
                return Err(EROFS.into());
            }
            let slot = self.install(fd, Object::Node(file.inode), status);
            self.files[slot].as_mut().expect("open description").device = Some(device);
            self.files[slot].as_mut().unwrap().mount = file.mount;
            self.open_names[slot] = resolved_name;
            return Ok(fd);
        }
        if flags & (3 | O_TRUNC) != 0 {
            self.check_mount_write(file.mount)?;
            self.check_tmpfs_writable(file.inode)?;
            if !created && file.inode >= FIRST_INODE {
                let fs_flags = self.ram.borrow().fs_flags(file.inode).unwrap_or(0);
                if fs_flags & ram::FS_IMMUTABLE_FL != 0 {
                    return Err((-1).into()); // EPERM
                }
                if fs_flags & ram::FS_APPEND_FL != 0
                    && ((flags & 3 != 0 && flags & O_APPEND == 0) || flags & O_TRUNC != 0)
                {
                    return Err((-1).into()); // EPERM
                }
            } else if !created && ext2::contains(file.inode) {
                let fs_flags = self
                    .ext2_media()
                    .and_then(|mut disk| self.ext2_mount.borrow().fs_flags(&mut disk, file.inode))
                    .unwrap_or(0);
                if fs_flags & ram::FS_IMMUTABLE_FL != 0 {
                    return Err((-1).into()); // EPERM
                }
                if fs_flags & ram::FS_APPEND_FL != 0
                    && ((flags & 3 != 0 && flags & O_APPEND == 0) || flags & O_TRUNC != 0)
                {
                    return Err((-1).into()); // EPERM
                }
            }
        }
        let writable_sysctl = procfs::is_writable_sysctl(file.inode);
        let wants_write = matches!(flags & 3, 1 | 2) || flags & O_TRUNC != 0;
        if overlay::contains(file.inode) && wants_write {
            self.overlay_check_writable(file.inode)?;
        } else if !writable_sysctl && file.inode < FIRST_INODE && wants_write {
            if ext2::contains(file.inode) {
                if !self.ext2_mount.borrow().writable() {
                    return Err(EROFS.into());
                }
            } else {
                if !fat::contains(file.inode) || !self.mount.get_mut().writable() {
                    return Err(EROFS.into());
                }
                if file.mode & 0o222 == 0 {
                    return Err((-13).into()); // EACCES
                }
            }
        }
        if file.mode & 0o170000 == 0o140000 {
            return Err(ENXIO.into());
        }
        if !file.is_file() && !file.is_directory() {
            return Err(EINVAL.into());
        }
        let control = file.is_file() && self.is_cgroup(file.inode);
        if control {
            self.cgroup_prepare_open(file.inode, flags)?;
        } else if file.is_file() && !created {
            self.prepare_file_open::<U, R>(fs, file.inode, flags)?;
        }
        self.install_open_node(fd, file, status, control, created, resolved_name);
        Ok(fd)
    }

    fn create_ram(
        &self,
        dir: Metadata,
        name: ram::ChildName<'_>,
        mode: u16,
        now: Option<(i64, u32)>,
    ) -> Result<u32> {
        let (mode, gid) = self.creation(dir, 0o100000 | mode & 0o7777);
        let inode = self.ram.borrow_mut().add_named(name, mode, now)?;
        self.assign_owner(inode, gid);
        Ok(inode)
    }

    // 创建打开描述时保留解析结果中的挂载实例。后续针对已打开文件的检查
    // 依赖本次打开所在的视图，即使同一节点也能从其他挂载点到达。
    fn install_open_node(
        &mut self,
        fd: usize,
        file: Located,
        status: usize,
        control: bool,
        created: bool,
        resolved_name: OpenName,
    ) {
        let slot = self.install_at(fd, Object::Node(file.inode), status, file.mount);
        if control && status & 3 != 0 {
            self.cgroups.open(
                slot,
                self.credentials,
                self.processes[self.active].cgroup_ns[0],
            );
        }
        let open = self.files[slot].as_mut().unwrap();
        open.regular_seek = file.is_file() && !procfs::is_proc(file.inode);
        self.open_names[slot] = resolved_name;
        if created {
            let name = (resolved_name.len != 0)
                .then_some(&resolved_name.name[..usize::from(resolved_name.len)]);
            self.notify_node_event(
                file.inode,
                resolved_name.parent,
                name,
                inotify::IN_CREATE,
                0,
                false,
                false,
            );
        }
        // O_PATH returned before this point.
        self.notify_inode_by_slot(slot, file.inode, inotify::IN_OPEN, file.is_directory());
    }

    // Path and handle opens must reject a live image before signalling a
    // lease holder. A blocked retry cannot publish an empty upper or truncate.
    fn prepare_file_open<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
        flags: usize,
    ) -> IoResult {
        let write = flags & (3 | O_TRUNC) != 0;
        let writable_sysctl = procfs::is_writable_sysctl(inode);
        if write && !writable_sysctl {
            self.check_exec_write_access(inode)?;
        }
        self.break_lease::<U>(inode, write, flags & O_NONBLOCK != 0)?;
        if write && overlay::contains(inode) {
            self.overlay_copy_up_file(fs, inode, flags & O_TRUNC != 0, U::realtime())?;
        }
        if flags & O_TRUNC != 0 && !writable_sysctl {
            self.resize_node::<U, R>(fs, inode, 0)?;
        }
        Ok(0)
    }

    fn chdir<U: User, R: ReadAt>(&mut self, fs: &mut Ext4<'_, R>, ptr: usize) -> Result<usize> {
        let mut path = [0; MAX_PATH];
        let path = U::path(ptr, &mut path)?;
        let meta = self.resolve(fs, self.paths[self.fs_index].cwd, path, true)?;
        if !meta.is_directory() {
            return Err(ENOTDIR);
        }
        self.search(meta.meta, Access::Filesystem)?;
        let old = self.paths[self.fs_index].cwd;
        self.paths[self.fs_index].cwd = meta.path();
        self.collect(old.inode);
        self.release_detached(old.mount);
        Ok(0)
    }

    fn fchdir<R: ReadAt>(&mut self, fs: &mut Ext4<'_, R>, fd: usize) -> Result<usize> {
        let (_, file) = self.open_file(fd)?;
        let Object::Node(inode) = file.object else {
            return Err(ENOTDIR);
        };
        let meta = self.metadata(fs, inode)?;
        if !meta.is_directory() {
            return Err(ENOTDIR);
        }
        self.search(meta, Access::Filesystem)?;
        let old = self.paths[self.fs_index].cwd;
        self.paths[self.fs_index].cwd = PathRef {
            inode,
            mount: file.mount,
        };
        self.collect(old.inode);
        self.release_detached(old.mount);
        Ok(0)
    }

    fn chroot<U: User, R: ReadAt>(&mut self, fs: &mut Ext4<'_, R>, ptr: usize) -> Result<usize> {
        let mut path = [0; MAX_PATH];
        let path = U::path(ptr, &mut path)?;
        let table = self.fs_index;
        let directory = self.resolve(fs, self.paths[table].cwd, path, true)?;
        if !directory.is_directory() {
            return Err(ENOTDIR);
        }
        self.search(directory.meta, Access::Filesystem)?;
        if !self
            .credentials
            .capable(crate::linux_credentials::CAP_SYS_CHROOT)
        {
            return Err(-1);
        }
        let old_root = core::mem::replace(&mut self.paths[table].root, directory.path());
        self.collect(old_root.inode);
        self.release_detached(old_root.mount);
        Ok(0)
    }

    fn getcwd<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        ptr: usize,
        capacity: usize,
    ) -> Result<usize> {
        let mut result = [0; MAX_PATH];
        let cwd = self.paths[self.fs_index].cwd;
        let root = self.paths[self.fs_index].root;
        if cwd.inode >= FIRST_INODE && self.ram.borrow().unlinked(cwd.inode) {
            return Err(ENOENT);
        }
        if overlay::contains(cwd.inode) && self.overlay_unlinked(cwd.inode) {
            return Err(ENOENT);
        }
        if ext2::contains(cwd.inode)
            && self
                .ext2_media()
                .is_ok_and(|mut disk| self.ext2_mount.borrow().is_unlinked(&mut disk, cwd.inode))
        {
            return Err(ENOENT);
        }
        let (mut start, reachable) = self.directory_path_from(fs, cwd, root, &mut result, false)?;
        if !reachable {
            let prefix = b"(unreachable)";
            let end = start;
            start = start.checked_sub(prefix.len()).ok_or(ENAMETOOLONG)?;
            result[start..end].copy_from_slice(prefix);
        }
        let bytes = &result[start..];
        if bytes.len() > capacity {
            return Err(ERANGE);
        }
        U::store(ptr, bytes)?;
        Ok(bytes.len())
    }

    #[inline(never)]
    fn directory_path<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        directory: u32,
        result: &mut [u8; MAX_PATH],
        allow_detached: bool,
    ) -> Result<usize> {
        self.directory_path_from(
            fs,
            PathRef {
                inode: directory,
                mount: self.mount_id(directory),
            },
            ROOT_PATH,
            result,
            allow_detached,
        )
        .map(|(start, _)| start)
    }

    fn directory_path_from<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        mut at: PathRef,
        root: PathRef,
        result: &mut [u8; MAX_PATH],
        allow_detached: bool,
    ) -> Result<(usize, bool)> {
        let mut cursor = result.len() - 1;
        while at != root && !self.is_ns_root(at) {
            if let Some(m) = self.instance_at_root(at) {
                if m.detached() || m.is_ns_root() {
                    break;
                }
                let file_name = m.file_names.map(|(_, name)| name);
                at = m.covered;
                if let Some(name) = file_name {
                    let mut steps = 0;
                    while steps < self.instances.len()
                        && let Some(under) = self.instance_at_root(at)
                    {
                        if under.file_names.is_none() || under.detached() || under.is_ns_root() {
                            break;
                        }
                        at = under.covered;
                        steps += 1;
                    }
                    let len = name.len as usize;
                    cursor = cursor.checked_sub(len + 1).ok_or(ENAMETOOLONG)?;
                    result[cursor] = b'/';
                    result[cursor + 1..cursor + 1 + len].copy_from_slice(&name.name[..len]);
                    at.inode = name.parent;
                }
                continue;
            }
            let directory = at.inode;
            if overlay::contains(directory) {
                let (parent, name, unlinked) = self.overlay_node_name(directory)?;
                if unlinked && !allow_detached {
                    return Err(ENOENT);
                }
                if name.len() >= cursor {
                    return Err(ENAMETOOLONG);
                }
                cursor -= name.len();
                result[cursor..cursor + name.len()].copy_from_slice(&name);
                cursor -= 1;
                result[cursor] = b'/';
                at.inode = parent;
                continue;
            }
            if directory >= FIRST_INODE
                || procfs::is_proc(directory)
                || directory == rtc::DEV
                || fat::contains(directory)
                || ext2::contains(directory)
            {
                let mut pid_name = [0; 10];
                let mut fat_name = [0; 255];
                let ram;
                let (name, parent) = if fat::contains(directory) {
                    let mount = self.mount.borrow();
                    let length = mount.name(directory, &mut fat_name)?;
                    (&fat_name[..length], mount.parent(directory)?)
                } else if ext2::contains(directory) {
                    let (length, parent) = self.ext2_mount.borrow().directory_name(
                        &mut self.ext2_media()?,
                        directory,
                        &mut fat_name,
                    )?;
                    (&fat_name[..length], parent)
                } else if directory == rtc::DEV {
                    (b"dev".as_slice(), ext4::ROOT)
                } else if procfs::is_proc(directory) {
                    if !self.proc_fresh {
                        return Err(EPROC_STALE);
                    }
                    // /sys uses procfs inodes but its parent is on the covering
                    // mount. Match walk("..") when reconstructing the path.
                    if directory == procfs::SYSFS_ROOT
                        && let Some(m) = self.instance_by_id(at.mount)
                        && m.is_proc_base()
                    {
                        at.mount = m.covered.mount;
                    }
                    self.proc_dir_name(directory, &mut pid_name)?
                } else {
                    ram = self.ram.borrow();
                    (
                        if allow_detached {
                            ram.entry_name(directory)?.0
                        } else {
                            ram.linked_name(directory)?
                        },
                        ram.parent(directory)?,
                    )
                };
                if name.len() >= cursor {
                    return Err(ENAMETOOLONG);
                }
                cursor -= name.len();
                result[cursor..cursor + name.len()].copy_from_slice(name);
                cursor -= 1;
                result[cursor] = b'/';
                at.inode = parent;
                continue;
            }
            let parent = self.lookup(fs, directory, b"..")?.inode;
            let mut found = false;
            let mut overflow = false;
            fs.read_directory(parent, 0, |entry| {
                if entry.inode != directory || matches!(entry.name, b"." | b"..") {
                    return true;
                }
                if entry.name.len() >= cursor {
                    overflow = true;
                    return false;
                }
                cursor -= entry.name.len();
                result[cursor..cursor + entry.name.len()].copy_from_slice(entry.name);
                cursor -= 1;
                result[cursor] = b'/';
                found = true;
                false
            })
            .map_err(errno)?;
            if overflow {
                return Err(ENAMETOOLONG);
            }
            if !found || parent == directory {
                return Err(ENOENT);
            }
            at.inode = parent;
        }
        if cursor == result.len() - 1 {
            cursor -= 1;
            result[cursor] = b'/';
        }
        Ok((cursor, at == root))
    }

    fn seek<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        delta: i64,
        whence: usize,
    ) -> Result<usize> {
        let (slot, file) = self.open_file(fd)?;
        if file.flags & O_PATH != 0 {
            return Err(EBADF);
        }
        let Object::Node(inode) = file.object else {
            return Err(ESPIPE);
        };
        if let Some(dev) = file.device {
            if loopdev::is_loop(dev) {
                let pos = self.loop_seek(dev, file.offset, delta, whence)?;
                self.files[slot].as_mut().unwrap().offset = pos;
                return Ok(pos as usize);
            }
            if ramdisk::is_device(dev) {
                let pos = ramdisk::seek(file.offset, delta, whence)?;
                self.files[slot].as_mut().unwrap().offset = pos;
                return Ok(pos as usize);
            }
            if self.blocks.capacity(dev).is_some() {
                let pos = self.blocks.seek(dev, file.offset, delta, whence)?;
                self.files[slot].as_mut().unwrap().offset = pos;
                return Ok(pos as usize);
            }
        }
        if let Some(device) = file.device {
            return if rtc::is_memory_device(device) && whence <= 2 {
                Ok(0)
            } else {
                Err(ESPIPE)
            };
        }
        if file.regular_seek && whence <= 1 {
            let base = if whence == 0 { 0 } else { file.offset };
            let offset = base
                .checked_add_signed(delta)
                .filter(|&value| value <= i64::MAX as u64)
                .ok_or(EINVAL)?;
            self.files[slot].as_mut().expect("open description").offset = offset;
            return Ok(offset as usize);
        }
        if inode >= FIRST_INODE && whence <= 2 {
            let (is_dir, size) = self.ram.borrow().seek_info(inode)?;
            if is_dir && !(whence == 0 && delta == 0) && !(whence == 1 && delta == 0) {
                return Err(EINVAL);
            }
            let base = match whence {
                0 => 0,
                1 => file.offset,
                _ => size,
            };
            let offset = base
                .checked_add_signed(delta)
                .filter(|&value| value <= i64::MAX as u64)
                .ok_or(EINVAL)?;
            self.files[slot].as_mut().expect("open description").offset = offset;
            return Ok(offset as usize);
        }
        let meta = self.metadata(fs, inode)?;
        if meta.is_directory() && !(whence == 0 && delta == 0) && !(whence == 1 && delta == 0) {
            return Err(EINVAL);
        }
        let offset = if matches!(whence, 3 | 4) && inode >= FIRST_INODE && meta.is_file() {
            self.ram
                .borrow()
                .seek_data_or_hole(inode, delta, whence == 3)?
        } else {
            let base = match whence {
                0 => 0,
                1 => file.offset,
                2 => meta.size,
                _ => return Err(EINVAL),
            };
            base.checked_add_signed(delta)
                .filter(|&value| value <= i64::MAX as u64)
                .ok_or(EINVAL)?
        };
        self.files[slot].as_mut().expect("open description").offset = offset;
        Ok(offset as usize)
    }

    #[allow(clippy::too_many_arguments)]
    /// Complete ordinary unmapped RAM writes on RV and LA without a second fd
    /// lookup, disk borrow, staging copy, or socket/wait setup. None leaves
    /// all state for the general path.
    #[cfg(any(target_arch = "riscv64", test))]
    pub(crate) fn try_ram_write<U: User>(
        &mut self,
        fd: usize,
        ptr: usize,
        len: usize,
    ) -> Result<Option<usize>> {
        self.try_ram_write_at::<U>(fd, ptr, len, None, U::realtime)
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    pub(crate) fn try_ram_write_at<U: User>(
        &mut self,
        fd: usize,
        ptr: usize,
        len: usize,
        offset: Option<i64>,
        timestamp: impl FnOnce() -> Option<(i64, u32)>,
    ) -> Result<Option<usize>> {
        if offset.is_some_and(|v| v < 0) {
            return Err(EINVAL);
        }
        let slot = self.fd(fd)?.slot();
        let file = self.files[slot].as_ref().expect("open description");
        let Object::Node(inode) = file.object else {
            return Ok(None);
        };
        if !file.regular_seek
            || inode < FIRST_INODE
            || file.device.is_some()
            || file.flags & (O_PATH | O_APPEND | O_DIRECT | O_SYNC | O_ASYNC) != 0
            || !matches!(file.flags & 3, 1 | 2)
            || len == 0
            || len > MAX_RW_COUNT
            || self.is_cgroup(inode)
            || self.inotifies.has_watches()
            || self.fanotifies.guards_access()
            || self.dnotifies.has_watches()
        {
            return Ok(None);
        }
        let position = match offset {
            Some(v) => v as u64,
            None => file.offset,
        };
        // The full dispatcher clips writes at RLIMIT_FSIZE and sends SIGXFSZ.
        if len as u64 > (U::fsize_limit() as u64).saturating_sub(position)
            || (!self.mapping_refs.is_empty() && !U::independent_ram_buffer(ptr, len, false))
        {
            return Ok(None);
        }
        self.check_mount_write(file.mount)?;
        self.check_tmpfs_writable(inode)?;
        let mut ram = self.ram.borrow_mut();
        let Some(moved) = ram.write_user::<U>(inode, position, ptr, len)? else {
            return Ok(None);
        };
        if moved != 0 {
            ram.touch_times(inode, true, true, timestamp());
            if offset.is_none() {
                self.files[slot].as_mut().unwrap().offset = position + moved as u64;
            }
        }
        Ok(Some(moved))
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    pub(crate) fn try_ram_read_at<U: User>(
        &mut self,
        fd: usize,
        ptr: usize,
        len: usize,
        offset: Option<i64>,
        timestamp: impl FnOnce() -> Option<(i64, u32)>,
    ) -> Result<Option<usize>> {
        if offset.is_some_and(|v| v < 0) {
            return Err(EINVAL);
        }
        let slot = self.fd(fd)?.slot();
        let file = *self.files[slot].as_ref().expect("open description");
        let Object::Node(inode) = file.object else {
            return Ok(None);
        };
        if !file.regular_seek
            || inode < FIRST_INODE
            || file.device.is_some()
            || file.flags & (O_PATH | O_DIRECT | O_SYNC | O_ASYNC) != 0
            || !matches!(file.flags & 3, 0 | 2)
            || len > MAX_RW_COUNT
            || self.is_cgroup(inode)
            || self.inotifies.has_watches()
            || self.fanotifies.guards_access()
            || self.dnotifies.has_watches()
        {
            return Ok(None);
        }
        if len == 0 {
            return Ok(Some(0));
        }
        if !self.mapping_refs.is_empty() && !U::independent_ram_buffer(ptr, len, true) {
            return Ok(None);
        }
        let position = match offset {
            Some(v) => v as u64,
            None => file.offset,
        };
        let Some(moved) = self
            .ram
            .borrow()
            .read_user::<U>(inode, position, ptr, len)?
        else {
            return Ok(None);
        };
        self.file_accessed_at(file, inode, false, timestamp);
        if offset.is_none() && moved != 0 {
            self.files[slot].as_mut().unwrap().offset = position + moved as u64;
        }
        Ok(Some(moved))
    }

    // 这里缓存的是一批连续调用中稳定的对象信息。准入失败只说明需要完整
    // 文件路径处理，不能据此报告文件不存在或访问被拒绝。
    /// Check the open description and notification state once per batch.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    fn populate_fast_ram_fd(&self, cache: &mut FastRamFd, fd: usize) -> Result<bool> {
        // 只缓存符合条件的普通 RAM 文件。返回 false 表示转入通用路径，不能当作传输完成。
        let slot = self.fd(fd)?.slot();
        let file = *self.files[slot].as_ref().expect("open description");
        if file.flags & (O_PATH | O_DIRECT | O_SYNC | O_ASYNC) != 0
            || file.device.is_some()
            || !file.regular_seek
        {
            return Ok(false);
        }
        let Object::Node(inode) = file.object else {
            return Ok(false);
        };
        if inode < FIRST_INODE {
            return Ok(false);
        }
        let node = self.ram.borrow().inspect_fast_node(inode)?;
        let no_notify = !self.is_cgroup(inode)
            && !self.inotifies.has_watches()
            && !self.fanotifies.guards_access()
            && !self.dnotifies.has_watches();
        let access = file.flags & 3;
        let can_read = no_notify && node.can_read && matches!(access, 0 | 2);
        let tmpfs_writable = self.check_tmpfs_writable(inode).is_ok();
        let can_write = no_notify
            && node.can_write
            && matches!(access, 1 | 2)
            && file.flags & O_APPEND == 0
            && self.check_mount_write(file.mount).is_ok()
            && tmpfs_writable;
        let atime_mode =
            if !can_read || file.flags & O_NOATIME != 0 || node.noatime || !tmpfs_writable {
                0
            } else {
                let flags = self.mount_flags(file.mount);
                if flags & (mount::MS_NOATIME | mount::MS_RDONLY) != 0 {
                    0
                } else if flags & mount::MS_RELATIME != 0 {
                    2
                } else {
                    1
                }
            };
        *cache = FastRamFd {
            fd,
            slot,
            node_index: node.index,
            inode,
            mount_root: node.mount_root,
            mount_limit: node.mount_limit,
            can_read,
            can_write,
            atime_mode,
        };
        Ok(true)
    }

    // 命中只比较编号。调用方一旦允许关闭、替换表项或修改映射等操作，
    // 必须先结束当前批次或清掉提示，再次从表中确认对象及权限。
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    #[inline]
    fn ensure_fast_ram_fd(&self, cache: &mut FastRamFd, fd: usize) -> Result<bool> {
        if cache.matches(fd) {
            return Ok(true);
        }
        self.populate_fast_ram_fd(cache, fd)
    }

    /// Direct unmapped RAM read into a pre-validated, resident, contiguous
    /// physical user buffer `dst..dst+len` using a batch-scoped `FastRamFd` cache.
    ///
    /// # Safety
    /// Caller must ensure `cache` was cleared at batch entry with no intervening
    /// fd/mount/mmap/notify/flag mutations, and `dst..dst+len` is a valid,
    /// resident, writable, non-aliased user buffer while guest execution is stopped.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    #[inline]
    pub(crate) unsafe fn fast_ram_read_raw(
        &mut self,
        cache: &mut FastRamFd,
        fd: usize,
        dst: *mut u8,
        len: usize,
        offset: Option<i64>,
        timestamp: impl FnOnce() -> Option<(i64, u32)>,
    ) -> Result<Option<usize>> {
        // 读文件会写入用户缓冲区，须验证写权限。描述符或映射变化后不能沿用旧缓存。
        if offset.is_some_and(|v| v < 0) {
            return Err(EINVAL);
        }
        if !self.ensure_fast_ram_fd(cache, fd)? || !cache.can_read || len > MAX_RW_COUNT {
            return Ok(None);
        }
        if len == 0 {
            return Ok(Some(0));
        }
        let slot = cache.slot;
        let position = match offset {
            Some(v) => v as u64,
            None => self.files[slot].as_ref().expect("open description").offset,
        };
        let atime = match cache.atime_mode {
            0 => None,
            1 => timestamp().map(|now| (now, false)),
            _ => timestamp().map(|now| (now, true)),
        };
        // SAFETY: `cache` is valid for this batch and `dst..dst+len` is validated writable.
        let moved = unsafe {
            self.ram
                .borrow_mut()
                .read_raw_fast(cache.node_index, position, dst, len, atime)?
        };
        if offset.is_none() && moved != 0 {
            self.files[slot].as_mut().unwrap().offset = position + moved as u64;
        }
        Ok(Some(moved))
    }

    /// Direct unmapped RAM write from a pre-validated, resident, contiguous
    /// physical user buffer `src..src+len` using a batch-scoped `FastRamFd` cache.
    ///
    /// # Safety
    /// Caller must ensure `cache` was cleared at batch entry with no intervening
    /// fd/mount/mmap/notify/flag mutations, and `src..src+len` is a valid,
    /// resident, readable, non-aliased user buffer while guest execution is stopped.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn fast_ram_write_raw(
        &mut self,
        cache: &mut FastRamFd,
        fd: usize,
        src: *const u8,
        len: usize,
        offset: Option<i64>,
        fsize_limit: usize,
        timestamp: impl FnOnce() -> Option<(i64, u32)>,
    ) -> Result<Option<usize>> {
        // 写文件需验证用户缓冲区的读权限。定位写使用显式偏移，不改变共享位置。
        if offset.is_some_and(|v| v < 0) {
            return Err(EINVAL);
        }
        if !self.ensure_fast_ram_fd(cache, fd)?
            || !cache.can_write
            || len == 0
            || len > MAX_RW_COUNT
        {
            return Ok(None);
        }
        let slot = cache.slot;
        let position = match offset {
            Some(v) => v as u64,
            None => self.files[slot].as_ref().expect("open description").offset,
        };
        if len as u64 > (fsize_limit as u64).saturating_sub(position) {
            return Ok(None);
        }
        // SAFETY: `cache` is valid for this batch and `src..src+len` is validated readable.
        let moved = unsafe {
            self.ram.borrow_mut().write_raw_fast(
                cache.node_index,
                cache.inode,
                cache.mount_root,
                cache.mount_limit,
                position,
                src,
                len,
                timestamp(),
            )?
        };
        if offset.is_none() && moved != 0 {
            self.files[slot].as_mut().unwrap().offset = position + moved as u64;
        }
        Ok(Some(moved))
    }

    /// Direct unmapped RAM vector I/O over pre-validated resident physical slices
    /// using a batch-scoped `FastRamFd` cache.
    ///
    /// # Safety
    /// Same preconditions as `fast_ram_read_raw` / `fast_ram_write_raw` for all slices.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn fast_ram_vector_raw(
        &mut self,
        cache: &mut FastRamFd,
        fd: usize,
        slices: &[(*mut u8, usize)],
        write: bool,
        offset: Option<i64>,
        fsize_limit: usize,
        timestamp: impl FnOnce() -> Option<(i64, u32)>,
    ) -> Result<Option<usize>> {
        // 每个分段都要按传输方向验权，首段可访问并不保证后续页面也可访问。
        if offset.is_some_and(|v| v < 0) {
            return Err(EINVAL);
        }
        if !self.ensure_fast_ram_fd(cache, fd)? {
            return Ok(None);
        }
        if (write && !cache.can_write) || (!write && !cache.can_read) {
            return Ok(None);
        }
        let mut total_req = 0usize;
        for &(_, len) in slices {
            let Some(next) = total_req.checked_add(len) else {
                return Ok(None);
            };
            total_req = next;
        }
        if total_req > MAX_RW_COUNT {
            return Ok(None);
        }
        if total_req == 0 {
            return Ok(Some(0));
        }
        let slot = cache.slot;
        let base_pos = match offset {
            Some(v) => v as u64,
            None => self.files[slot].as_ref().expect("open description").offset,
        };
        // 向量共用一次起始位置。写入额度不足时在复制第一段前交还普通路径，
        // 否则普通路径若从头重试会写入两次。显式给定 offset 时不回写共享位置。
        if write {
            if total_req as u64 > (fsize_limit as u64).saturating_sub(base_pos) {
                return Ok(None);
            }
            // SAFETY: `cache` is valid for this batch and all slices are validated readable.
            let done = unsafe {
                self.ram.borrow_mut().write_slices_fast(
                    cache.node_index,
                    cache.inode,
                    cache.mount_root,
                    cache.mount_limit,
                    base_pos,
                    slices,
                    timestamp(),
                )?
            };
            if offset.is_none() && done != 0 {
                self.files[slot].as_mut().unwrap().offset = base_pos + done as u64;
            }
            Ok(Some(done))
        } else {
            let atime = match cache.atime_mode {
                0 => None,
                1 => timestamp().map(|now| (now, false)),
                _ => timestamp().map(|now| (now, true)),
            };
            // SAFETY: `cache` is valid for this batch and all slices are validated writable.
            let done = unsafe {
                self.ram
                    .borrow_mut()
                    .read_slices_fast(cache.node_index, base_pos, slices, atime)?
            };
            if offset.is_none() && done != 0 {
                self.files[slot].as_mut().unwrap().offset = base_pos + done as u64;
            }
            Ok(Some(done))
        }
    }

    /// Batch-cached `lseek` for regular RAM files without borrowing the block device.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    #[inline]
    pub(crate) fn fast_ram_lseek(
        &mut self,
        cache: &mut FastRamFd,
        fd: usize,
        delta: i64,
        whence: usize,
    ) -> Result<Option<usize>> {
        if whence > 2 {
            return Ok(None);
        }
        if !self.ensure_fast_ram_fd(cache, fd)? {
            return Ok(None);
        }
        let slot = cache.slot;
        let offset = match whence {
            0 => {
                if delta < 0 {
                    return Err(EINVAL);
                }
                delta as u64
            }
            1 => self.files[slot]
                .as_ref()
                .expect("open description")
                .offset
                .checked_add_signed(delta)
                .filter(|&value| value <= i64::MAX as u64)
                .ok_or(EINVAL)?,
            _ => (self.ram.borrow().node_size_fast(cache.node_index) as u64)
                .checked_add_signed(delta)
                .filter(|&value| value <= i64::MAX as u64)
                .ok_or(EINVAL)?,
        };
        self.files[slot].as_mut().expect("open description").offset = offset;
        Ok(Some(offset as usize))
    }

    /// Batch-cached `fsync`/`fdatasync` for regular RAM files.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    #[inline]
    pub(crate) fn fast_ram_sync(
        &mut self,
        cache: &mut FastRamFd,
        fd: usize,
    ) -> Result<Option<usize>> {
        if cache.matches(fd) {
            return Ok(Some(0));
        }
        self.try_ram_sync(fd)
    }

    /// Return `(fd, &mut offset)` for the currently cached batch-scoped regular
    /// RAM fd so single-hart trap assembly can serve `lseek(SEEK_SET|SEEK_CUR)`
    /// without leaving trap mode. Valid only until the end of the active batch.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    #[inline]
    pub(crate) fn fast_ram_offset_ptr(&mut self, cache: &FastRamFd) -> Option<(usize, *mut u64)> {
        if cache.fd == usize::MAX {
            return None;
        }
        let file = self.files[cache.slot].as_mut()?;
        Some((cache.fd, core::ptr::addr_of_mut!(file.offset)))
    }

    /// # Safety
    /// Keep `dst` writable for `len` bytes and disjoint from the RAM file pool
    /// through the entire read, including the timestamp callback.
    #[cfg(test)]
    pub(crate) unsafe fn try_ram_read_raw(
        &mut self,
        fd: usize,
        dst: *mut u8,
        len: usize,
        offset: Option<i64>,
        timestamp: impl FnOnce() -> Option<(i64, u32)>,
    ) -> Result<Option<usize>> {
        let mut cache = FastRamFd::EMPTY;
        // SAFETY: caller upholds `fast_ram_read_raw` buffer contract.
        unsafe { self.fast_ram_read_raw(&mut cache, fd, dst, len, offset, timestamp) }
    }

    /// # Safety
    /// Keep `src` readable and initialized for `len` bytes, disjoint from every
    /// RAM page the write may change. Do not invalidate it in the callback.
    #[cfg(test)]
    pub(crate) unsafe fn try_ram_write_raw(
        &mut self,
        fd: usize,
        src: *const u8,
        len: usize,
        offset: Option<i64>,
        fsize_limit: usize,
        timestamp: impl FnOnce() -> Option<(i64, u32)>,
    ) -> Result<Option<usize>> {
        let mut cache = FastRamFd::EMPTY;
        // SAFETY: caller upholds `fast_ram_write_raw` buffer contract.
        unsafe { self.fast_ram_write_raw(&mut cache, fd, src, len, offset, fsize_limit, timestamp) }
    }

    /// # Safety
    /// Pin each nonempty slice through the operation. File writes consume initialized
    /// source bytes, file reads need writable destinations. User buffers must not
    /// alias the RAM file pool or the slice descriptors.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn try_ram_vector_raw(
        &mut self,
        fd: usize,
        slices: &[(*mut u8, usize)],
        write: bool,
        offset: Option<i64>,
        fsize_limit: usize,
        timestamp: impl FnOnce() -> Option<(i64, u32)>,
    ) -> Result<Option<usize>> {
        let mut cache = FastRamFd::EMPTY;
        // SAFETY: caller upholds `fast_ram_vector_raw` buffer contract.
        unsafe {
            self.fast_ram_vector_raw(
                &mut cache,
                fd,
                slices,
                write,
                offset,
                fsize_limit,
                timestamp,
            )
        }
    }

    /// Fast `lseek` for regular RAM files without borrowing the block device.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    pub(crate) fn try_ram_lseek(
        &mut self,
        fd: usize,
        delta: i64,
        whence: usize,
    ) -> Result<Option<usize>> {
        let mut cache = FastRamFd::EMPTY;
        self.fast_ram_lseek(&mut cache, fd, delta, whence)
    }

    /// Fast `fsync`/`fdatasync` for regular RAM files.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    pub(crate) fn try_ram_sync(&self, fd: usize) -> Result<Option<usize>> {
        let slot = self.fd(fd)?.slot();
        let file = self.files[slot].as_ref().expect("open description");
        if file.flags & O_PATH != 0 || file.device.is_some() {
            return Ok(None);
        }
        if matches!(file.object, Object::Node(inode) if inode >= FIRST_INODE) {
            return Ok(Some(0));
        }
        Ok(None)
    }

    fn io<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        ptr: usize,
        len: usize,
        write: bool,
        offset: Option<i64>,
    ) -> IoResult {
        self.io_with_append::<U, R>(fs, fd, ptr, len, write, offset, false, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn io_with_append<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        ptr: usize,
        len: usize,
        write: bool,
        offset: Option<i64>,
        force_append: bool,
        first_chunk: bool,
    ) -> IoResult {
        let (slot, file) = self.open_file(fd)?;
        if file.flags & O_PATH != 0
            || (write && file.flags & 3 == 0)
            || (!write && file.flags & 3 == 1)
        {
            return Err(EBADF.into());
        }
        let position = match offset {
            Some(value) if value < 0 => return Err(EINVAL.into()),
            Some(value) => value as u64,
            None => file.offset,
        };
        if let Some(dev) = file.device {
            if loopdev::is_loop(dev) {
                let count = self.loop_transfer::<U>(dev, position, ptr, len, write)?;
                if offset.is_none() {
                    self.files[slot].as_mut().unwrap().offset = position + count as u64;
                }
                return Ok(count);
            }
            if ramdisk::is_device(dev) {
                let count = self.ramdisk_transfer::<U>(dev, position, ptr, len, write)?;
                if offset.is_none() {
                    self.files[slot].as_mut().unwrap().offset = position + count as u64;
                }
                return Ok(count);
            }
            if self.blocks.capacity(dev).is_some() {
                let count = self.blocks.transfer::<U>(dev, position, ptr, len, write)?;
                if write && count > 0 && file.flags & O_DSYNC != 0 {
                    self.blocks.flush(dev)?;
                }
                if offset.is_none() {
                    self.files[slot].as_mut().unwrap().offset = position + count as u64;
                }
                return Ok(count);
            }
        }
        if let Some(device) = file.device
            && rtc::is_memory_device(device)
        {
            if write {
                let count = len.min(MAX_RW_COUNT);
                return if count == 0 || U::check(ptr, count, false) {
                    Ok(count)
                } else {
                    Err(EFAULT.into())
                };
            }
            if device == rtc::NULL {
                return Ok(0);
            }
            let count = len.min(IO_BYTES);
            if count != 0 {
                U::store(ptr, &[0; IO_BYTES][..count])?;
            }
            return Ok(count);
        }
        if let Object::Node(inode) = file.object
            && file.device.is_none()
        {
            if write {
                self.check_mount_write(file.mount)?;
            }
            let append = write && (file.flags & O_APPEND != 0 || force_append);
            let position = if inode >= FIRST_INODE {
                let size = self.ram.borrow().regular_size(inode)?;
                if append { size } else { position }
            } else {
                let meta = self.metadata(fs, inode)?;
                if meta.is_directory() {
                    return Err(EISDIR.into());
                }
                if append { meta.size } else { position }
            };
            if self.is_cgroup(inode) {
                let count = self.cgroup_io::<U>(slot, inode, position, ptr, len, write)?;
                if offset.is_none() {
                    self.files[slot].as_mut().unwrap().offset = position + count as u64;
                }
                return Ok(count);
            }
            let len = if write && !procfs::is_writable_sysctl(inode) {
                self.bounded_write::<U>(position, len)?
            } else {
                len
            };
            if write && inode >= FIRST_INODE {
                self.ram
                    .borrow()
                    .write_preflight(inode, position, len, false)?;
            }
            if len == 0 {
                return Ok(0);
            }
            if write && procfs::is_writable_sysctl(inode) {
                let (count, drop_mask) =
                    procfs::write_sysctl::<U>(inode, ptr, len, position, &mut self.networks)?;
                if drop_mask & 1 != 0 {
                    fs.storage().drop_read_cache();
                }
                if drop_mask & 2 != 0 {
                    self.directory_index.get_mut().invalidate();
                    self.overlay_drop_caches();
                }
                if offset.is_none() {
                    self.files[slot].as_mut().expect("open description").offset += count as u64;
                }
                return Ok(count);
            }
            if write
                && !fat::contains(inode)
                && !ext2::contains(inode)
                && !overlay::contains(inode)
                && inode < FIRST_INODE
            {
                return Err(EROFS.into());
            }
            if first_chunk && !write && !file.nonotify {
                self.fanotify_access(slot, inode)?;
            }
            let count = self.transfer_file::<U, R>(fs, inode, position, ptr, len, write)?;
            if !write {
                self.file_accessed::<U>(file, inode, false);
            }
            if offset.is_none() && count != 0 {
                self.files[slot].as_mut().expect("open description").offset =
                    position + count as u64;
            }
            if count != 0
                && !file.nonotify
                && (self.inotifies.has_watches()
                    || self.fanotifies.has_marks()
                    || self.dnotifies.has_watches())
            {
                self.notify_inode_by_slot(
                    slot,
                    inode,
                    if write {
                        inotify::IN_MODIFY
                    } else {
                        inotify::IN_ACCESS
                    },
                    false,
                );
            }
            return Ok(count);
        }
        if let Object::Node(_) = file.object
            && file.device == Some(rtc::URANDOM)
        {
            if offset.is_some() {
                return Err(ESPIPE.into());
            }
            return self
                .read_entropy::<U>(ptr, len.min(IO_BYTES))
                .map_err(Into::into);
        }
        // A named FIFO can be opened for both reading and writing.
        let object = match file.object {
            Object::Fifo(end) if write => Object::PipeWrite(end.queue),
            Object::Fifo(end) => Object::PipeRead(end.queue),
            object => object,
        };
        let nonblock = file.flags & O_NONBLOCK != 0;
        let count = match object {
            #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
            Object::Socket(_) => return Err(ESPIPE.into()), // Sockets do not support positioned I/O.
            Object::Stdin if offset.is_none() => 0, // Suite stdin is attached to /dev/null.
            Object::Console if offset.is_none() => {
                let mut buffer = self.io_scratch.borrow_mut();
                let len = len.min(buffer.len());
                let bytes = &mut buffer[..len];
                U::load(ptr, bytes)?;
                U::console_write(bytes);
                len
            }
            Object::Stdin | Object::Console => return Err(ESPIPE.into()),
            Object::EventFd(index) if offset.is_none() => {
                return self.eventfd_io::<U>(index, ptr, len, write, nonblock);
            }
            Object::FsContext | Object::MountNs(_) => {
                return Err((if offset.is_some() {
                    ESPIPE
                } else if write {
                    EINVAL
                } else {
                    -61
                })
                .into());
            }
            Object::EventFd(_) => return Err(ESPIPE.into()),
            Object::Epoll(_) => {
                return Err((if offset.is_some() { ESPIPE } else { EINVAL }).into());
            }
            Object::TimerFd(index) if offset.is_none() && !write => {
                return self.timerfd_read::<U>(index, ptr, len, nonblock);
            }
            Object::TimerFd(_) => {
                return Err((if offset.is_some() { ESPIPE } else { EINVAL }).into());
            }
            Object::Inotify(index) if offset.is_none() && !write => {
                return self.inotify_read::<U>(index, ptr, len, nonblock);
            }
            Object::Inotify(_) => {
                return Err((if offset.is_some() { ESPIPE } else { EINVAL }).into());
            }
            Object::Fanotify(index) if offset.is_none() && !write => {
                return self.read_fanotify::<U>(index, nonblock, ptr, len);
            }
            Object::Fanotify(index) if offset.is_none() => {
                return self.fanotify_reply::<U>(index, ptr, len);
            }
            Object::Fanotify(_) => {
                return Err((if offset.is_some() { ESPIPE } else { EINVAL }).into());
            }
            Object::PipeRead(index) if offset.is_none() => {
                let target = len.min(MAX_RW_COUNT);
                if target == 0 {
                    return Ok(0);
                }
                let mut buffer = self.io_scratch.borrow_mut();
                let mut total = 0;
                while total < target {
                    let step = (target - total).min(buffer.len());
                    if step == ram::BLOCK
                        && let Some(dst) = ptr.checked_add(total)
                        && let Some(result) =
                            self.pipes.transfer_block::<U>(self.ram, index, dst, false)
                    {
                        if let Err(err) = result {
                            if total == 0 {
                                return Err(err.into());
                            }
                            break;
                        }
                        total += step;
                        continue;
                    }
                    let nb = nonblock || total != 0;
                    let count =
                        match self
                            .pipes
                            .peek(&self.ram.borrow(), index, &mut buffer[..step], nb)
                        {
                            Ok(n) => n,
                            Err(_) if total != 0 => break,
                            Err(error) => return Err(error),
                        };
                    if count == 0 {
                        break;
                    }
                    let dst = ptr.checked_add(total).ok_or(EFAULT)?;
                    if let Err(error) = U::store(dst, &buffer[..count]) {
                        if total != 0 {
                            break;
                        }
                        return Err(error.into());
                    }
                    self.pipes.consume(&mut self.ram.borrow_mut(), index, count);
                    total += count;
                    if count < step || self.pipes.is_packet_mode(index) {
                        break;
                    }
                }
                return Ok(total);
            }
            Object::PipeWrite(index) if offset.is_none() => {
                let target = len.min(MAX_RW_COUNT);
                if target == 0 {
                    return Ok(0);
                }
                let large = target > PIPE_BUF;
                let mut total = 0;
                {
                    let mut buffer = self.io_scratch.borrow_mut();
                    while total < target {
                        let step = (target - total).min(buffer.len());
                        let src = ptr.checked_add(total).ok_or(EFAULT)?;
                        if step == ram::BLOCK
                            && let Some(result) =
                                self.pipes.transfer_block::<U>(self.ram, index, src, true)
                        {
                            if let Err(err) = result {
                                if total == 0 {
                                    return Err(err.into());
                                }
                                break;
                            }
                            total += step;
                            continue;
                        }
                        if let Err(error) = U::load(src, &mut buffer[..step]) {
                            if total != 0 {
                                break;
                            }
                            return Err(error.into());
                        }
                        let nb = nonblock || total != 0;
                        match self.pipes.push(
                            &mut self.ram.borrow_mut(),
                            index,
                            &buffer[..step],
                            nb,
                            large,
                        ) {
                            Ok(n) => {
                                total += n;
                                if n < step {
                                    break;
                                }
                            }
                            Err(_) if total != 0 => break,
                            Err(error) => return Err(error),
                        }
                    }
                }
                if total > 0 {
                    self.notify_async_pipe_read(index);
                }
                return Ok(total);
            }
            Object::PipeRead(_) | Object::PipeWrite(_) => return Err(ESPIPE.into()),
            Object::UnixStream(_) => return Err(ESPIPE.into()),
            Object::UnixSocket(_) => {
                return Err((if offset.is_some() { ESPIPE } else { -107 }).into());
            }
            Object::Node(_) if file.device == Some(rtc::RTC0) => {
                // Raw RTC reads wait for interrupts. Only calendar ioctls are supported.
                return Err((if offset.is_some() { ESPIPE } else { -95 }).into());
            }
            Object::Node(_) | Object::Fifo(_) => unreachable!("file transfer already dispatched"),
        };
        if offset.is_none() {
            self.files[slot].as_mut().expect("open description").offset = position + count as u64;
        }
        Ok(count)
    }

    // 写入合并视图时，真正接收数据的可能是新建的上层文件。应先完成
    // 写入目标的选择，后面的传输才使用与目标一致的节点和存储后端。
    fn transfer_file<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        mut inode: u32,
        position: u64,
        ptr: usize,
        len: usize,
        write: bool,
    ) -> Result<usize> {
        if write && overlay::contains(inode) {
            inode = self.overlay_copy_up_file(fs, inode, false, U::realtime())?;
        }
        if write {
            self.check_tmpfs_writable(inode)?;
        }
        let len = len.min(MAX_RW_COUNT);
        if !write && inode <= fs.inode_limit() {
            let file = self.directory_index.get_mut().mapped_file(fs, inode)?;
            let mut buffer = self.io_scratch.borrow_mut();
            return Self::read_ext4::<U, R>(fs.storage(), &file, position, ptr, len, &mut buffer);
        }
        // Keep direct reads downstream of fanotify_access, even on retry
        // after the last mark disappeared. Both RV and LA use unrolled word
        // copies directly into/out of resident RAM pages when unmapped.
        let direct = cfg!(any(
            target_arch = "riscv64",
            target_arch = "loongarch64",
            test
        ));
        // A *different* file can back the user buffer. Its first touch
        // may need this same RAM store to pin a file page. Do not prefault
        // the entire request: later pages may be beyond EOF or inaccessible.
        if direct
            && inode >= FIRST_INODE
            && (self.mapping_refs.is_empty() || U::independent_ram_buffer(ptr, len, !write))
        {
            if write {
                let mut ram = self.ram.borrow_mut();
                if let Some(count) = ram.write_user::<U>(inode, position, ptr, len)? {
                    if count != 0 {
                        ram.touch_times(inode, true, true, U::realtime());
                    }
                    return Ok(count);
                }
            } else if let Some(count) = self
                .ram
                .borrow()
                .read_user::<U>(inode, position, ptr, len)?
            {
                return Ok(count);
            }
        }

        let mut buffer = self.io_scratch.borrow_mut();
        let mut done = 0;
        if inode >= FIRST_INODE {
            // Specialized buffered path for RAM files (used on LoongArch and for
            // mapped RAM files on RISC-V). Avoids redundant backend dispatch and
            // updates mtime/ctime once per syscall rather than per page chunk.
            while done < len {
                let address = match ptr.checked_add(done) {
                    Some(addr) => addr,
                    None if done != 0 => break,
                    None => return Err(EFAULT),
                };
                let offset = position + done as u64;
                let max_step = (len - done).min(IO_BYTES);
                let count = max_step.min(ram::BLOCK - address % ram::BLOCK);
                let count = if write {
                    count.min(ram::BLOCK - (offset % ram::BLOCK as u64) as usize)
                } else {
                    count
                };
                let bytes = &mut buffer[..count];
                let step = if write {
                    U::load(address, bytes)
                        .and_then(|()| self.ram.borrow_mut().write(inode, offset, bytes))
                } else {
                    // End the borrow before store can fault in a file page.
                    let read = self.ram.borrow().read(inode, offset, bytes);
                    read.and_then(|moved| {
                        if moved != 0 {
                            U::store(address, &bytes[..moved])?;
                        }
                        Ok(moved)
                    })
                };
                match step {
                    Ok(moved) => {
                        done += moved;
                        if moved < count {
                            break;
                        }
                    }
                    Err(_) if done != 0 => break,
                    Err(error) => return Err(error),
                }
            }
            if write && done != 0 {
                self.ram
                    .borrow_mut()
                    .touch_times(inode, true, true, U::realtime());
            }
            return Ok(done);
        }
        let mut transfer = |done: usize, count: usize| -> Result<(usize, usize)> {
            let address = ptr.checked_add(done).ok_or(EFAULT)?;
            let offset = position + done as u64;
            // A copy fault or exhausted RAM pages can stop the transfer at
            // a page boundary while preserving all bytes already moved.
            let count = count.min(ram::BLOCK - address % ram::BLOCK);
            let count = if write {
                count.min(ram::BLOCK - (offset % ram::BLOCK as u64) as usize)
            } else {
                count
            };
            let bytes = &mut buffer[..count];
            let moved = if write {
                U::load(address, bytes)?;
                if ext2::contains(inode) {
                    self.ext2_mount.borrow_mut().write_file(
                        &mut self.ext2_media()?,
                        inode,
                        offset,
                        bytes,
                        U::realtime().map_or(0, |time| time.0),
                    )?
                } else {
                    self.mount.borrow_mut().write(
                        &mut self.fat_media()?,
                        inode,
                        offset,
                        bytes,
                        U::realtime().map(|time| time.0),
                    )?
                }
            } else {
                let moved = self.read_node(fs, inode, offset, bytes)?;
                if moved != 0 {
                    U::store(address, &bytes[..moved])?;
                }
                moved
            };
            Ok((moved, count))
        };
        while done < len {
            match transfer(done, (len - done).min(IO_BYTES)) {
                Ok((moved, count)) => {
                    done += moved;
                    if moved < count {
                        break;
                    }
                }
                Err(_) if done != 0 => break,
                Err(error) => return Err(error),
            }
        }
        Ok(done)
    }

    fn read_ext4<U: User, R: ReadAt>(
        disk: &mut R,
        file: &ext4::MappedFile,
        offset: u64,
        ptr: usize,
        len: usize,
        buffer: &mut [u8; IO_BYTES],
    ) -> Result<usize> {
        let length = len.min(file.size().saturating_sub(offset) as usize);
        let mut done = 0;
        while done < length {
            let position = offset + done as u64;
            // A user address and a disk offset need not have the same page
            // alignment. Fetch each filesystem block once and commit each
            // user page separately so a later fault preserves the prefix.
            let span = (IO_BYTES - position as usize % IO_BYTES).min(length - done);
            let bytes = &mut buffer[..span];
            let read = match file.read_at(disk, position, bytes).map_err(errno) {
                Ok(read) => read,
                Err(_) if done != 0 => break,
                Err(error) => return Err(error),
            };
            let mut bytes = &bytes[..read];
            while !bytes.is_empty() {
                let copy = ptr.checked_add(done).ok_or(EFAULT).and_then(|addr| {
                    let count = bytes.len().min(IO_BYTES - addr % IO_BYTES);
                    U::store(addr, &bytes[..count])?;
                    Ok(count)
                });
                match copy {
                    Ok(count) => {
                        done += count;
                        bytes = &bytes[count..];
                    }
                    Err(_) if done != 0 => return Ok(done),
                    Err(error) => return Err(error),
                }
            }
            if read < span {
                break;
            }
        }
        Ok(done)
    }

    pub(super) fn read_node<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
        offset: u64,
        output: &mut [u8],
    ) -> Result<usize> {
        if fat::contains(inode) {
            self.mount
                .borrow()
                .read(&mut self.fat_media()?, inode, offset, output)
        } else if ext2::contains(inode) {
            self.ext2_mount
                .borrow()
                .read_file(&mut self.ext2_media()?, inode, offset, output)
        } else if overlay::contains(inode) {
            self.overlay_read(fs, inode, offset, output)
        } else if let Some(file) = self.runtime_file(inode) {
            Ok(file.read(offset, output))
        } else if procfs::is_mounts(inode) || procfs::mountinfo_pid(inode).is_some() {
            self.proc_metadata(inode)?;
            let root = self.proc_mount_root(inode);
            self.read_mounts(
                fs,
                root,
                procfs::mountinfo_pid(inode).is_some(),
                offset,
                output,
            )
        } else if let Some(pid) = procfs::maps_pid(inode) {
            self.read_proc_maps(fs, pid, offset, output)
        } else if procfs::is_proc(inode) {
            if !self.proc_fresh {
                return Err(EPROC_STALE);
            }
            self.proc_read(fs, inode, offset, output)
        } else if self.is_cgroup(inode) {
            self.cgroup_read(inode, offset, output)
        } else if inode >= FIRST_INODE {
            self.ram.borrow().read(inode, offset, output)
        } else {
            let file = self.directory_index.borrow_mut().mapped_file(fs, inode)?;
            file.read_at(fs.storage(), offset, output).map_err(errno)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn vector<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        ptr: usize,
        vectors: usize,
        write: bool,
        offset: Option<i64>,
        rwf_flags: u32,
    ) -> IoResult {
        const RWF_HIPRI: u32 = 0x01;
        const RWF_DSYNC: u32 = 0x02;
        const RWF_SYNC: u32 = 0x04;
        const RWF_NOWAIT: u32 = 0x08;
        const RWF_APPEND: u32 = 0x10;
        const RWF_KNOWN: u32 = RWF_HIPRI | RWF_DSYNC | RWF_SYNC | RWF_NOWAIT | RWF_APPEND;
        if offset.is_some_and(|position| position < 0) {
            return Err(EINVAL.into());
        }
        let (slot, file) = self.open_file(fd)?;
        if file.flags & O_PATH != 0 {
            return Err(EBADF.into());
        }
        if rwf_flags & !RWF_KNOWN != 0 {
            return Err((-95).into()); // EOPNOTSUPP
        }
        if offset.is_some() && !matches!(file.object, Object::Node(_)) {
            return Err(ESPIPE.into());
        }
        if (write && file.flags & 3 == 0) || (!write && file.flags & 3 == 1) {
            return Err(EBADF.into());
        }
        if rwf_flags & RWF_NOWAIT != 0 && !matches!(file.object, Object::Node(_)) {
            return Err((-95).into()); // EOPNOTSUPP
        }
        if vectors > 1024 {
            return Err(EINVAL.into());
        }
        if vectors == 0 {
            return Ok(0);
        }
        // Snapshot the descriptors before transferring any data. A read may
        // copy over the user's iovec array and every length must be checked
        // before a write can change the file or its cursor.
        let mut inline = [0; 8 * 16];
        let mut large = alloc::vec::Vec::new();
        let bytes = vectors * 16;
        let snapshot = if bytes <= inline.len() {
            &mut inline[..bytes]
        } else {
            large.try_reserve_exact(bytes).map_err(|_| -12isize)?;
            large.resize(bytes, 0);
            &mut large
        };
        U::load(ptr, snapshot)?;
        let entries = snapshot.as_chunks::<16>().0;
        if entries
            .iter()
            .any(|entry| iovec(entry).1 > isize::MAX as usize)
        {
            return Err(EINVAL.into());
        }
        if write
            && let Object::Node(inode) = file.object
            && self.is_cgroup(inode)
        {
            self.check_mount_write(file.mount)?;
            let count = self.cgroup_write::<U>(slot, inode, entries.iter().map(iovec))?;
            if offset.is_none() {
                let position = if file.flags & O_APPEND != 0 || rwf_flags & RWF_APPEND != 0 {
                    0
                } else {
                    file.offset
                };
                self.files[slot].as_mut().unwrap().offset = position + count as u64;
            }
            return Ok(count);
        }
        // A writev of up to PIPE_BUF is one pipe write, even with many vectors.
        let write_pipe = match file.object {
            Object::PipeWrite(index) => Some(index),
            Object::Fifo(end) => Some(end.queue),
            _ => None,
        };
        if write
            && offset.is_none()
            && let Some(index) = write_pipe
        {
            let mut buffer = [0; PIPE_BUF];
            let mut used = 0;
            let mut large = false;
            for entry in entries {
                let (address, len) = iovec(entry);
                let copy = len.min(buffer.len() - used);
                if copy > 0 {
                    U::load(address, &mut buffer[used..used + copy])?;
                }
                used += copy;
                if copy < len {
                    large = true;
                    break;
                }
            }
            let count = self.pipes.push(
                &mut self.ram.borrow_mut(),
                index,
                &buffer[..used],
                file.flags & O_NONBLOCK != 0,
                large,
            )?;
            if count > 0 {
                self.notify_async_pipe_read(index);
            }
            return Ok(count);
        }
        let force_append = write && rwf_flags & RWF_APPEND != 0;
        let mut total = 0;
        for entry in entries {
            let (base, len) = iovec(entry);
            let len = len.min(MAX_RW_COUNT - total);
            if len == 0 {
                continue;
            }
            let position = match offset {
                Some(start) => match start.checked_add(total as i64) {
                    Some(position) => Some(position),
                    None if total != 0 => break,
                    None => return Err(EINVAL.into()),
                },
                None => None,
            };
            match self.io_with_append::<U, R>(
                fs,
                fd,
                base,
                len,
                write,
                position,
                force_append,
                total == 0,
            ) {
                Ok(count) => {
                    total += count;
                    if count < len || total == MAX_RW_COUNT {
                        break;
                    }
                }
                Err(_) if total != 0 => break,
                Err(error) => return Err(error),
            }
        }
        if write && total > 0 && rwf_flags & (RWF_DSYNC | RWF_SYNC) != 0 {
            if let Some(dev) = file.device
                && self.blocks.capacity(dev).is_some()
            {
                self.blocks.flush(dev)?;
            } else if let Object::Node(inode) = file.object
                && fat::contains(inode)
            {
                self.mount.borrow().flush(&mut self.fat_media()?)?;
            } else if let Object::Node(inode) = file.object
                && ext2::contains(inode)
            {
                self.ext2_mount
                    .borrow()
                    .sync(&mut self.ext2_media()?, U::realtime().map(|t| t.0))?;
            }
        }
        Ok(total)
    }

    fn sync_file<R: ReadAt>(&self, _fs: &mut Ext4<'_, R>, fd: usize) -> Result<usize> {
        let (_, file) = self.open_file(fd)?;
        if file.flags & O_PATH != 0 {
            return Err(EBADF);
        }
        if let Some(dev) = file.device {
            if loopdev::is_loop(dev) || ramdisk::is_device(dev) {
                return Ok(0);
            }
            if self.blocks.capacity(dev).is_some() {
                return self.blocks.flush(dev);
            }
        }
        match file.object {
            Object::Node(inode) if fat::contains(inode) => {
                self.mount.borrow().flush(&mut self.fat_media()?)?;
                Ok(0)
            }
            Object::Node(inode) if ext2::contains(inode) => {
                self.ext2_mount
                    .borrow()
                    .sync(&mut self.ext2_media()?, None)?;
                Ok(0)
            }
            Object::Node(_) if file.device.is_none() => Ok(0),
            _ => Err(EINVAL),
        }
    }

    fn getdents<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        ptr: usize,
        capacity: usize,
    ) -> Result<usize> {
        let (slot, file) = self.open_file(fd)?;
        if file.flags & O_PATH != 0 {
            return Err(EBADF);
        }
        let Object::Node(inode) = file.object else {
            return Err(ENOTDIR);
        };
        let meta = self.metadata(fs, inode)?;
        if !meta.is_directory() {
            return Err(ENOTDIR);
        }
        if (inode >= FIRST_INODE || ext2::contains(inode)) && meta.links == 0 {
            return Err(ENOENT);
        }
        let mut buffer = [0; IO_BYTES];
        let capacity = capacity.min(buffer.len());
        let mut used = 0;
        let mut full = false;
        let at = PathRef {
            inode,
            mount: file.mount,
        };
        let parent_override = if at == self.paths[self.fs_index].root {
            Some(inode)
        } else if self.instance_at_root(at).is_some() {
            Some(self.walk(fs, at, b"..")?.inode)
        } else {
            None
        };
        let mut emit = |inode: u32, kind: u8, name: &[u8], next: u64| {
            let inode = if name == b".." {
                parent_override.unwrap_or(inode)
            } else {
                inode
            };
            let length = (19 + name.len() + 1).next_multiple_of(8);
            if length > capacity - used {
                full = true;
                return false;
            }
            let record = &mut buffer[used..used + length];
            record[..8].copy_from_slice(&u64::from(inode).to_le_bytes());
            record[8..16].copy_from_slice(&next.to_le_bytes());
            record[16..18].copy_from_slice(&(length as u16).to_le_bytes());
            record[18] = kind;
            record[19..19 + name.len()].copy_from_slice(name);
            used += length;
            true
        };
        let mut next = file.offset;
        // Disk entries precede the root's mount point and then RAM entries.
        // The mount-point cookie is beyond the maximum EXT4 directory size.
        const DEVICE_COOKIE: u64 = RAM_COOKIE
            - (rtc::DEVICE_SLOTS
                + runtime::SLOTS
                + blocks::COUNT
                + loopdev::SLOTS
                + ramdisk::SLOTS
                + 3) as u64;
        const MOUNT_COOKIE: u64 = DEVICE_COOKIE - 1;
        let devices = self.overlay_entries(inode);
        if fat::contains(inode) {
            let parent = self.mounted_parent(fs, inode)?;
            next = self.mount.borrow_mut().directory(
                &mut self.fat_media()?,
                inode,
                next,
                parent,
                &mut emit,
            )?;
        } else if ext2::contains(inode) {
            let parent = self.mounted_parent(fs, inode)?;
            next = self.ext2_mount.borrow().directory(
                &mut self.ext2_media()?,
                inode,
                next,
                parent,
                &mut emit,
            )?;
        } else if overlay::contains(inode) {
            next = self.overlay_getdents(fs, inode, next, &mut emit)?;
        } else if procfs::is_proc(inode) {
            next = self.proc_entries(inode, next, &mut emit);
        } else if inode == rtc::DEV {
            if next == 0 && emit(inode, 4, b".", 1) {
                next = 1;
            }
            if next == 1 && emit(ext4::ROOT, 4, b"..", DEVICE_COOKIE) {
                next = DEVICE_COOKIE;
            }
        } else if inode >= FIRST_INODE {
            if next == 0 && emit(inode, 4, b".", 1) {
                next = 1;
            }
            if next == 1 {
                let parent = if let Some(parent) = parent_override {
                    parent
                } else {
                    match self.tmpfs_root(inode) {
                        Some(mount) => self.tmpfs_parent(fs, mount)?,
                        None => self.ram.borrow().parent(inode)?,
                    }
                };
                if emit(parent, 4, b"..", DEVICE_COOKIE) {
                    next = DEVICE_COOKIE;
                }
            }
        } else if next < MOUNT_COOKIE {
            next = fs
                .read_directory(inode, next, |entry| {
                    if (inode == ext4::ROOT && entry.name == b"proc")
                        || devices
                            .iter()
                            .flatten()
                            .any(|(_, _, name)| entry.name == *name)
                    {
                        return true; // The mount point shadows any lower entry.
                    }
                    let kind = [0, 8, 4, 2, 6, 1, 12, 10][usize::from(entry.kind)];
                    emit(entry.inode, kind, entry.name, entry.next)
                })
                .map_err(errno)?;
            if next == self.metadata(fs, inode)?.size {
                next = MOUNT_COOKIE;
            }
        }
        if next == MOUNT_COOKIE
            && (inode != ext4::ROOT || emit(procfs::ROOT, 4, b"proc", DEVICE_COOKIE))
        {
            next = DEVICE_COOKIE;
        }
        while (DEVICE_COOKIE..RAM_COOKIE).contains(&next) {
            let slot = (next - DEVICE_COOKIE) as usize;
            if devices[slot].is_some_and(|(child, kind, name)| !emit(child, kind, name, next + 1)) {
                break;
            }
            next += 1;
        }
        if !procfs::is_proc(inode)
            && !fat::contains(inode)
            && !ext2::contains(inode)
            && next >= RAM_COOKIE
        {
            for (index, child, kind, name) in self
                .ram
                .borrow()
                .children(inode, (next - RAM_COOKIE) as usize)
            {
                let cookie = RAM_COOKIE + index as u64 + 1;
                if !emit(child, kind, name, cookie) {
                    break;
                }
                next = cookie;
            }
        }
        if full && used == 0 {
            return Err(EINVAL);
        }
        U::store(ptr, &buffer[..used])?;
        self.file_accessed::<U>(file, inode, true);
        self.files[slot].as_mut().expect("open description").offset = next;
        Ok(used)
    }

    fn readahead<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        offset: i64,
        count: usize,
    ) -> Result<usize> {
        let (_, file) = self.open_file(fd)?;
        if file.flags & O_PATH != 0 || file.flags & 3 == 1 {
            return Err(EBADF);
        }
        if offset < 0 {
            return Err(EINVAL);
        }
        let Object::Node(inode) = file.object else {
            return Err(EINVAL);
        };
        if file.device.is_some() || procfs::is_proc(inode) {
            return Err(EINVAL);
        }
        let meta = self.metadata(fs, inode)?;
        if !meta.is_file() {
            return Err(EINVAL);
        }
        // Warm bounded EXT4 blocks into the block cache; RAM/FAT reads are no-ops.
        if inode <= fs.inode_limit() && count != 0 {
            let start = offset as u64;
            if start < meta.size {
                let mut scratch = [0u8; IO_BYTES];
                let warm = meta.size.saturating_sub(start).min(count as u64).min(65536) as usize;
                let mut done = 0;
                while done < warm {
                    let step = (warm - done).min(scratch.len());
                    if self
                        .read_node(fs, inode, start + done as u64, &mut scratch[..step])
                        .is_err()
                    {
                        break;
                    }
                    done += step;
                }
            }
        }
        Ok(0)
    }

    fn fadvise64<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        offset: i64,
        len: i64,
        advice: u32,
    ) -> Result<usize> {
        let (_, file) = self.open_file(fd as u32 as usize)?;
        if file.flags & O_PATH != 0 {
            return Err(EBADF);
        }
        match file.object {
            Object::PipeRead(_)
            | Object::PipeWrite(_)
            | Object::Fifo(_)
            | Object::UnixStream(_)
            | Object::UnixSocket(_)
            | Object::FsContext
            | Object::MountNs(_)
            | Object::EventFd(_)
            | Object::Epoll(_)
            | Object::TimerFd(_)
            | Object::Inotify(_)
            | Object::Fanotify(_) => {
                return Err(ESPIPE);
            }
            #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
            Object::Socket(_) => return Err(ESPIPE),
            Object::Stdin | Object::Console => {}
            Object::Node(inode) => {
                let meta = self.metadata(fs, inode)?;
                if matches!(meta.mode & 0o170000, 0o010000 | 0o140000) {
                    return Err(ESPIPE);
                }
                if len < 0 || advice > 5 {
                    return Err(EINVAL);
                }
                if advice == 3 && meta.is_file() && inode <= fs.inode_limit() && offset >= 0 {
                    let count = if len == 0 {
                        meta.size.saturating_sub(offset as u64)
                    } else {
                        len as u64
                    };
                    let warm = meta
                        .size
                        .saturating_sub(offset as u64)
                        .min(count)
                        .min(65536) as usize;
                    if warm != 0 {
                        let mut scratch = [0u8; IO_BYTES];
                        let mut done = 0;
                        while done < warm {
                            let step = (warm - done).min(scratch.len());
                            if self
                                .read_node(
                                    fs,
                                    inode,
                                    offset as u64 + done as u64,
                                    &mut scratch[..step],
                                )
                                .is_err()
                            {
                                break;
                            }
                            done += step;
                        }
                    }
                }
                return Ok(0);
            }
        }
        if len < 0 || advice > 5 {
            return Err(EINVAL);
        }
        Ok(0)
    }

    fn sync_file_range<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        offset: i64,
        nbytes: i64,
        flags: u32,
    ) -> Result<usize> {
        if offset < 0 || nbytes < 0 || offset.checked_add(nbytes).is_none() || flags & !7 != 0 {
            return Err(EINVAL);
        }
        let (_, file) = self.open_file(fd as u32 as usize)?;
        if file.flags & O_PATH != 0 {
            return Err(EBADF);
        }
        let Object::Node(inode) = file.object else {
            return Err(ESPIPE);
        };
        if file.device.is_some() {
            return Err(ESPIPE);
        }
        let meta = self.metadata(fs, inode)?;
        if !meta.is_file() && !meta.is_directory() && (meta.mode & 0o170000 != 0o060000) {
            return Err(ESPIPE);
        }
        if fat::contains(inode) {
            self.mount.borrow().flush(&mut self.fat_media()?)?;
        } else if ext2::contains(inode) {
            self.ext2_mount
                .borrow()
                .sync(&mut self.ext2_media()?, None)?;
        }
        Ok(0)
    }

    fn fd_metadata<R: ReadAt>(&self, fs: &mut Ext4<'_, R>, fd: usize) -> Result<Located> {
        let (slot, file) = self.open_file(fd)?;
        self.fd_metadata_for(fs, slot, file).map(|meta| Located {
            meta,
            mount: file.mount,
        })
    }

    fn fd_metadata_for<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        slot: usize,
        file: OpenFile,
    ) -> Result<Metadata> {
        match file.object {
            Object::Node(inode) => self.metadata(fs, inode),
            Object::Fifo(end) => self.metadata(fs, end.inode),
            Object::UnixStream(_) | Object::UnixSocket(_) => Ok(unix::metadata(slot)),
            Object::FsContext => Ok(fs_context::metadata(slot)),
            Object::MountNs(ns) => Ok(Metadata {
                inode: procfs::MNT_NS_INO_BASE + ns,
                mode: 0o100444,
                size: 0,
                uid: 0,
                gid: 0,
                rdev: 0,
                links: 1,
                blocks: 0,
                atime: (0, 0),
                mtime: (0, 0),
                ctime: (0, 0),
            }),
            Object::EventFd(index) => Ok(eventfd::EventFds::metadata(index)),
            Object::Epoll(index) => Ok(epoll::Epolls::metadata(index)),
            Object::TimerFd(index) => Ok(timerfd::TimerFds::metadata(index)),
            Object::Inotify(index) => Ok(inotify::Inotifies::metadata(index)),
            Object::Fanotify(index) => Ok(fanotify::Fanotifies::metadata(index)),
            Object::PipeRead(index) | Object::PipeWrite(index) => Ok(Metadata {
                inode: PIPE_FIRST_INODE + index as u32,
                mode: 0o010600,
                size: 0,
                uid: 0,
                gid: 0,
                rdev: 0,
                links: 1,
                blocks: 0,
                atime: (0, 0),
                mtime: (0, 0),
                ctime: (0, 0),
            }),
            Object::Stdin | Object::Console => Ok(Metadata {
                inode: 1,
                mode: 0o020620,
                size: 0,
                uid: 0,
                gid: 0,
                rdev: (5 << 8) | 1,
                links: 1,
                blocks: 0,
                atime: (0, 0),
                mtime: (0, 0),
                ctime: (0, 0),
            }),
            #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
            Object::Socket(_) => Ok(unix::metadata(slot)),
        }
    }

    /// Read a complete target so that pathname expansion cannot silently follow
    /// a truncated name. Only readlinkat truncates, at the userspace copy.
    fn link_target<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        meta: Metadata,
        output: &mut [u8],
    ) -> Result<usize> {
        if !meta.is_symlink() {
            return Err(EINVAL);
        }
        if procfs::is_proc(meta.inode) && !self.proc_fresh {
            return Err(EPROC_STALE);
        }
        if let Some(result) = self.proc.self_target(
            meta.inode,
            self.proc_pid(),
            self.has_live_pid(self.proc_pid()),
            output,
        ) {
            return result;
        }
        if let Some(exe) = self.proc.executable(meta.inode) {
            return self.exe_path(fs, exe, output);
        }
        if let Some(inode) = self.proc_directory_target(meta.inode)? {
            return self.proc_directory_path(fs, inode, output);
        }
        if let Some(ns) = self.proc_ns_mnt_id(meta.inode)? {
            return Self::format_mnt_ns_link(ns, output);
        }
        if let Some((table, generation, fd)) = procfs::decode_fd_entry(meta.inode) {
            return self.proc_fd_link_target(fs, table, generation, fd, output);
        }
        if ramdisk::is_alias(meta.inode) && !self.blocks.has_primary_part2() {
            let target = ramdisk::alias_target();
            if target.len() > output.len() {
                return Err(ENAMETOOLONG);
            }
            output[..target.len()].copy_from_slice(target);
            return Ok(target.len());
        }
        if meta.size > output.len() as u64 {
            return Err(ENAMETOOLONG);
        }
        if overlay::contains(meta.inode) {
            self.overlay_link_target(fs, meta.inode, output)
        } else if ext2::contains(meta.inode) {
            self.ext2_mount
                .borrow()
                .read_link(&mut self.ext2_media()?, meta.inode, output)
        } else if meta.inode >= FIRST_INODE {
            self.ram.borrow().read(meta.inode, 0, output)
        } else {
            fs.read_link(meta.inode, output).map_err(errno)
        }
    }

    fn proc_pid(&self) -> u32 {
        let pid = self.processes[self.active].pid;
        if pid < PROC_PID_MAX { pid as u32 } else { 0 }
    }

    #[inline(never)]
    fn exe_path<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        exe: ExecIdentity,
        output: &mut [u8],
    ) -> Result<usize> {
        let ram;
        let (parent, name, linked) = if let Some(entry) = exe.entry {
            ram = self.ram.borrow();
            ram.entry_location(entry)
        } else {
            (exe.parent, &exe.name[..usize::from(exe.len)], true)
        };
        let mut path = [0; MAX_PATH];
        let start = self.directory_path(fs, parent, &mut path, true)?;
        let directory = &path[start..path.len() - 1];
        let sep = if parent == ext4::ROOT { &b""[..] } else { b"/" };
        let suffix = if linked { &b""[..] } else { b" (deleted)" };
        let parts = [directory, sep, name, suffix];
        let mut offset = 0;
        for part in parts {
            let end = offset + part.len();
            output
                .get_mut(offset..end)
                .ok_or(ENAMETOOLONG)?
                .copy_from_slice(part);
            offset = end;
        }
        Ok(offset)
    }

    fn read_link<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        path: usize,
        output: usize,
        capacity: usize,
    ) -> Result<usize> {
        if capacity as isize <= 0 {
            return Err(EINVAL);
        }
        let mut buffer = [0; MAX_PATH];
        let path = U::path(path, &mut buffer)?;
        let meta = if path.is_empty() {
            if fd as isize == AT_FDCWD {
                return Err(ENOENT);
            }
            let (_, file) = self.open_file(fd as u32 as usize)?;
            let Object::Node(inode) = file.object else {
                return Err(EINVAL);
            };
            self.metadata(fs, inode)?
        } else {
            let base = self.base(fs, fd, path)?;
            self.resolve(fs, base, path, false)?.meta
        };
        let count = self.link_target(fs, meta, &mut buffer)?.min(capacity);
        U::store(output, &buffer[..count])?;
        Ok(count)
    }

    fn access_at<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        dirfd: usize,
        path: usize,
        mode: u32,
        flags: usize,
    ) -> Result<usize> {
        const X_OK: u32 = 1;
        const W_OK: u32 = 2;
        const R_OK: u32 = 4;
        const AT_SYMLINK_NOFOLLOW: usize = 0x100;
        const AT_EACCESS: usize = 0x200;
        const AT_EMPTY_PATH: usize = 0x1000;
        const LOOKUP_FLAGS: usize = AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH;
        if mode & !(R_OK | W_OK | X_OK) != 0 || flags & !(LOOKUP_FLAGS | AT_EACCESS) != 0 {
            return Err(EINVAL);
        }

        let which = if flags & AT_EACCESS == 0 {
            Access::Real
        } else {
            Access::Effective
        };
        let node = self.metadata_as::<U, R>(fs, dirfd, path, flags & LOOKUP_FLAGS, which)?;
        if !self
            .credentials
            .allows(which, node.uid, node.gid, node.mode, mode)
            || (mode & X_OK != 0
                && node.is_file()
                && self.mount_flags(node.mount) & mount::MS_NOEXEC != 0)
        {
            return Err(-13); // EACCES
        }
        // RAM is writable and ordinary lower directories accept new names in
        // the RAM overlay. Existing lower files and the device/proc views are
        // read-only, matching open and parent_and_name.
        if mode & W_OK != 0 && (node.is_file() || node.is_directory() || node.is_symlink()) {
            self.check_mount_write(node.mount)?;
            if overlay::contains(node.inode) {
                return self.overlay_check_writable(node.inode).map(|_| 0);
            }
            self.check_tmpfs_writable(node.inode)?;
            if node.inode >= FIRST_INODE && self.ram.borrow().is_immutable(node.inode) {
                return Err(-13); // EACCES: immutable inode
            }
        }
        if mode & W_OK != 0 && fat::contains(node.inode) {
            if !self.mount.borrow().writable() {
                return Err(EROFS);
            }
            if node.mode & 0o222 == 0 {
                return Err(-13); // EACCES: FAT read-only attribute.
            }
        } else if mode & W_OK != 0 && ext2::contains(node.inode) {
            if !self.ext2_mount.borrow().writable() {
                return Err(EROFS);
            }
            if self
                .ext2_media()
                .and_then(|mut disk| self.ext2_mount.borrow().fs_flags(&mut disk, node.inode))
                .unwrap_or(0)
                & ram::FS_IMMUTABLE_FL
                != 0
            {
                return Err(-13); // EACCES: immutable inode
            }
        } else if mode & W_OK != 0
            && !rtc::is_memory_device(node.inode)
            && !self.blocks.writable(node.inode)
            && !self.loops.writable(node.inode)
            && !(ramdisk::is_device(node.inode) && self.ramdisk.borrow().writable(node.inode))
            && node.inode < FIRST_INODE
            && (!node.is_directory() || procfs::is_proc(node.inode) || node.inode == rtc::DEV)
        {
            return Err(EROFS);
        }
        Ok(0)
    }

    fn stat_at<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        path: usize,
        ptr: usize,
        flags: usize,
    ) -> Result<usize> {
        let node = self.metadata_at::<U, R>(fs, fd, path, flags)?;
        write_stat::<U>(ptr, node.meta, self.stat_device(node.inode))
    }

    fn metadata_at<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        path: usize,
        flags: usize,
    ) -> Result<Located> {
        self.metadata_as::<U, R>(fs, fd, path, flags, Access::Filesystem)
    }

    fn metadata_as<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        path: usize,
        flags: usize,
        access: Access,
    ) -> Result<Located> {
        const NOFOLLOW: usize = 0x100;
        const EMPTY_PATH: usize = 0x1000;
        const NO_AUTOMOUNT: usize = 0x800;
        const SYNC_TYPE: usize = 0x6000;
        if flags & !(NOFOLLOW | EMPTY_PATH | NO_AUTOMOUNT | SYNC_TYPE) != 0
            || flags & SYNC_TYPE == SYNC_TYPE
        {
            return Err(EINVAL);
        }
        with_user_path::<U, _, isize>(path, |path| {
            if path.is_empty() {
                if flags & EMPTY_PATH == 0 {
                    return Err(ENOENT);
                }
                return self.empty_path_metadata(fs, fd);
            }
            let base = self.base(fs, fd, path)?;
            self.resolve_entry(
                fs,
                base,
                path,
                flags & NOFOLLOW == 0,
                ResolveOptions {
                    access,
                    ..ResolveOptions::NONE
                },
                None,
                None,
                None,
            )
        })
    }

    fn empty_path_metadata<R: ReadAt>(&self, fs: &mut Ext4<'_, R>, fd: usize) -> Result<Located> {
        if fd as isize == AT_FDCWD {
            return self.located(fs, self.paths[self.fs_index].cwd);
        }
        self.fd_metadata(fs, fd)
    }
}

fn with_user_path<U: User, T, E: From<isize>>(
    pointer: usize,
    f: impl FnOnce(&str) -> core::result::Result<T, E>,
) -> core::result::Result<T, E> {
    let mut short = [0u8; 128];
    match U::path(pointer, &mut short) {
        Ok(path) => f(path),
        Err(ENAMETOOLONG) => {
            let mut long = [0u8; MAX_PATH];
            let path = U::path(pointer, &mut long)?;
            f(path)
        }
        Err(error) => Err(error.into()),
    }
}

// 读取一项 64 位 iovec 只验证了描述符本身和长度表示范围。
// 负载指针是否可读或可写还取决于传输方向和实际触及的用户页。
fn read_iovec<U: User>(address: usize) -> Result<(usize, usize)> {
    let mut entry = [0; 16];
    U::load(address, &mut entry)?;
    let vector = iovec(&entry);
    (vector.1 <= isize::MAX as usize)
        .then_some(vector)
        .ok_or(EINVAL)
}

fn iovec(entry: &[u8; 16]) -> (usize, usize) {
    let base = usize::from_le_bytes(entry[..8].try_into().unwrap());
    let len = usize::from_le_bytes(entry[8..].try_into().unwrap());
    (base, len)
}

fn write_stat<U: User>(ptr: usize, meta: Metadata, device: blocks::DeviceNumber) -> Result<usize> {
    U::store(ptr, &encode_stat(meta, device))?;
    Ok(0)
}

#[inline(always)]
fn encode_stat(meta: Metadata, device: blocks::DeviceNumber) -> [u8; 128] {
    let mut bytes = [0; 128];
    bytes[0..8].copy_from_slice(&u64::from(device.encoded()).to_le_bytes());
    bytes[8..16].copy_from_slice(&u64::from(meta.inode).to_le_bytes());
    bytes[16..20].copy_from_slice(&u32::from(meta.mode).to_le_bytes());
    bytes[20..24].copy_from_slice(&u32::from(meta.links).to_le_bytes());
    bytes[24..28].copy_from_slice(&meta.uid.to_le_bytes());
    bytes[28..32].copy_from_slice(&meta.gid.to_le_bytes());
    bytes[32..40].copy_from_slice(&u64::from(meta.rdev).to_le_bytes());
    bytes[48..56].copy_from_slice(&meta.size.to_le_bytes());
    bytes[56..60].copy_from_slice(&4096u32.to_le_bytes());
    bytes[64..72].copy_from_slice(&meta.blocks.to_le_bytes());
    bytes[72..80].copy_from_slice(&meta.atime.0.to_le_bytes());
    bytes[80..88].copy_from_slice(&u64::from(meta.atime.1).to_le_bytes());
    bytes[88..96].copy_from_slice(&meta.mtime.0.to_le_bytes());
    bytes[96..104].copy_from_slice(&u64::from(meta.mtime.1).to_le_bytes());
    bytes[104..112].copy_from_slice(&meta.ctime.0.to_le_bytes());
    bytes[112..120].copy_from_slice(&u64::from(meta.ctime.1).to_le_bytes());
    bytes
}

#[inline(always)]
fn encode_statx(
    meta: Located,
    device: blocks::DeviceNumber,
    attributes: u64,
    attributes_mask: u64,
) -> [u8; 256] {
    let mut bytes = [0; 256];
    bytes[136..140].copy_from_slice(&device.major.to_le_bytes());
    bytes[140..144].copy_from_slice(&device.minor.to_le_bytes());
    bytes[144..152].copy_from_slice(&u64::from(meta.mount).to_le_bytes());
    // Linux statx writes the device major and minor as separate u32s.
    if let Some((major, minor)) = meta.device() {
        bytes[128..132].copy_from_slice(&major.to_le_bytes());
        bytes[132..136].copy_from_slice(&minor.to_le_bytes());
    }
    bytes[0..4].copy_from_slice(&0x17ffu32.to_le_bytes());
    bytes[4..8].copy_from_slice(&4096u32.to_le_bytes());
    bytes[8..16].copy_from_slice(&attributes.to_le_bytes());
    bytes[16..20].copy_from_slice(&u32::from(meta.links).to_le_bytes());
    bytes[20..24].copy_from_slice(&meta.uid.to_le_bytes());
    bytes[24..28].copy_from_slice(&meta.gid.to_le_bytes());
    bytes[28..30].copy_from_slice(&meta.mode.to_le_bytes());
    bytes[32..40].copy_from_slice(&u64::from(meta.inode).to_le_bytes());
    bytes[40..48].copy_from_slice(&meta.size.to_le_bytes());
    bytes[48..56].copy_from_slice(&meta.blocks.to_le_bytes());
    bytes[56..64].copy_from_slice(&attributes_mask.to_le_bytes());
    bytes[64..72].copy_from_slice(&meta.atime.0.to_le_bytes());
    bytes[72..76].copy_from_slice(&meta.atime.1.to_le_bytes());
    bytes[96..104].copy_from_slice(&meta.ctime.0.to_le_bytes());
    bytes[104..108].copy_from_slice(&meta.ctime.1.to_le_bytes());
    bytes[112..120].copy_from_slice(&meta.mtime.0.to_le_bytes());
    bytes[120..124].copy_from_slice(&meta.mtime.1.to_le_bytes());
    bytes
}

fn errno(error: ext4::Error) -> isize {
    match error {
        ext4::Error::NotFound => ENOENT,
        ext4::Error::NotDirectory => ENOTDIR,
        ext4::Error::NotRegularFile => EISDIR,
        ext4::Error::InvalidPath => EINVAL,
        ext4::Error::SymlinkLoop => ELOOP,
        _ => EIO,
    }
}

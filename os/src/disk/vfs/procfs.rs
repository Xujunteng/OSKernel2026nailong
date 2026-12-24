// SPDX-License-Identifier: GPL-3.0-only
//! Kernel views for mounts, managed memory, live tasks and sysctls.
//!
//! 这里同时使用 PID、进程槽和合成 inode。PID 是用户看到的编号，槽号用于查找
//! 当前快照，代次用于拒绝已经复用的槽。解析链接时还需回到活动文件表，
//! 目录枚举时看到的名字本身不能保证对象到读取时仍然存在。
use super::{
    EISDIR, ENAMETOOLONG, ENOENT, FIRST_INODE, MAX_FDS, MAX_FILE_TABLES, MAX_PATH, Metadata,
    O_CLOEXEC, O_PATH, Object, PROC_PID_MAX, Result, ext4, fat, rtc, runtime,
};
use super::{ExecIdentity, Ext4, FileState, ReadAt};
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicUsize, Ordering};

pub(super) const ROOT: u32 = FIRST_INODE - 2;
pub(super) const MOUNTS: u32 = FIRST_INODE - 1;
const MEMINFO: u32 = ROOT - 1;
const SYS: u32 = MEMINFO - 1;
const KERNEL: u32 = SYS - 1;
const PID_MAX: u32 = KERNEL - 1;
pub(super) const TAINTED: u32 = PID_MAX - 1;
const SELF: u32 = TAINTED - 1;
const CPUINFO: u32 = SELF - 1;
const FS: u32 = CPUINFO - 1;
pub(super) const PIPE_MAX_SIZE: u32 = FS - 1;
pub(super) const PIPE_USER_PAGES_SOFT: u32 = PIPE_MAX_SIZE - 1;
pub(super) const LEASE_BREAK_TIME: u32 = PIPE_USER_PAGES_SOFT - 1;
const VERSION: u32 = LEASE_BREAK_TIME - 1;
const FILESYSTEMS: u32 = VERSION - 1;
pub(super) const BOOT: u32 = FILESYSTEMS - 1;
pub(super) const BOOT_CONFIG: u32 = BOOT - 1;
pub(super) const SYSFS_ROOT: u32 = BOOT_CONFIG - 1;
const SYSFS_BLOCK: u32 = SYSFS_ROOT - 1;
const SYSFS_LOOP_DIR_FIRST: u32 = SYSFS_BLOCK - super::loopdev::COUNT as u32;
const SYSFS_LOOP_STAT_FIRST: u32 = SYSFS_LOOP_DIR_FIRST - super::loopdev::COUNT as u32;
pub(super) const LIB_DIR: u32 = SYSFS_LOOP_STAT_FIRST - 1;
pub(super) const LIB_MODULES: u32 = LIB_DIR - 1;
const LIB_MODULES_REL: u32 = LIB_MODULES - 1;
const LIB_MODULES_BUILTIN: u32 = LIB_MODULES_REL - 1;
const LIB_MODULES_DEP: u32 = LIB_MODULES_BUILTIN - 1;
const INOTIFY_DIR: u32 = LIB_MODULES_DEP - 1;

fn sysfs_loop_dir_index(inode: u32) -> Option<usize> {
    (SYSFS_LOOP_DIR_FIRST..SYSFS_BLOCK)
        .contains(&inode)
        .then(|| (inode - SYSFS_LOOP_DIR_FIRST) as usize)
}

fn sysfs_loop_stat_index(inode: u32) -> Option<usize> {
    (SYSFS_LOOP_STAT_FIRST..SYSFS_LOOP_DIR_FIRST)
        .contains(&inode)
        .then(|| (inode - SYSFS_LOOP_STAT_FIRST) as usize)
}

pub(super) const RELEASE_NAME: &[u8] = crate::linux_process_abi::CURRENT_RELEASE;
pub(super) const BOOT_CONFIG_NAME: &[u8] = crate::linux_process_abi::CURRENT_BOOT_CONFIG;

const MODULES_BUILTIN_TEXT: &[u8] = b"\
kernel/drivers/block/brd.ko\n\
kernel/drivers/block/loop.ko\n\
kernel/fs/ext2/ext2.ko\n\
kernel/fs/fat/vfat.ko\n\
kernel/fs/overlayfs/overlay.ko\n";

pub(super) const KERNEL_CONFIG_TEXT: &[u8] = b"\
CONFIG_64BIT=y\n\
CONFIG_MMU=y\n\
CONFIG_POSIX_TIMERS=y\n\
CONFIG_FUTEX=y\n\
CONFIG_EPOLL=y\n\
CONFIG_EVENTFD=y\n\
CONFIG_TIMERFD=y\n\
CONFIG_FHANDLE=y\n\
CONFIG_INOTIFY_USER=y\n\
CONFIG_FANOTIFY=y\n\
CONFIG_DNOTIFY=y\n\
CONFIG_FILE_LOCKING=y\n\
CONFIG_ADVISE_SYSCALLS=y\n\
CONFIG_MEMFD_CREATE=y\n\
CONFIG_SHMEM=y\n\
CONFIG_TMPFS=y\n\
CONFIG_TMPFS_XATTR=y\n\
CONFIG_OVERLAY_FS=y\n\
CONFIG_EXT2_FS=y\n\
CONFIG_EXT2_FS_XATTR=y\n\
CONFIG_EXT4_FS=y\n\
CONFIG_VFAT_FS=y\n\
CONFIG_CGROUPS=y\n\
CONFIG_CPUSETS=y\n\
CONFIG_PROC_FS=y\n\
CONFIG_BLK_DEV_RAM=y\n\
CONFIG_BLK_DEV_LOOP=y\n\
CONFIG_UNIX=y\n\
CONFIG_INET=y\n\
CONFIG_SYSVIPC=y\n";
const INOTIFY_MAX_QUEUED: u32 = INOTIFY_DIR - 1;
const INOTIFY_MAX_INSTANCES: u32 = INOTIFY_MAX_QUEUED - 1;
const INOTIFY_MAX_WATCHES: u32 = INOTIFY_MAX_INSTANCES - 1;
// Boot-global sticky flags. Resetting the test workspace does not clear them.
static TAINT: AtomicUsize = AtomicUsize::new(0);
// Per-case resettable filesystem sysctls matching Linux defaults.
const DEFAULT_PIPE_MAX_SIZE: usize = 1 << 20;
const DEFAULT_PIPE_USER_PAGES_SOFT: usize = 16 * 1024;
const DEFAULT_LEASE_BREAK_TIME: usize = 45;
static PIPE_MAX_SIZE_VALUE: AtomicUsize = AtomicUsize::new(DEFAULT_PIPE_MAX_SIZE);
static PIPE_USER_PAGES_SOFT_VALUE: AtomicUsize = AtomicUsize::new(DEFAULT_PIPE_USER_PAGES_SOFT);
static LEASE_BREAK_TIME_VALUE: AtomicUsize = AtomicUsize::new(DEFAULT_LEASE_BREAK_TIME);
// Reserve one directory and its entries for each valid PID. The range
// depends on the PID limit, independently of the open file-table capacity.
const STRIDE: u32 = 15;
const CGROUPS: u32 = INOTIFY_MAX_WATCHES - 1;
const DEVICES: u32 = CGROUPS - 1;
const SYSTEM: u32 = DEVICES - 1;
const CPU: u32 = SYSTEM - 1;
const NODE: u32 = CPU - 1;
const CPU_ONLINE: u32 = NODE - 1;
// Both ports run only the boot CPU. It has no per-CPU hotplug control.
const CPU0: u32 = CPU_ONLINE - 1;
const CPU_POSSIBLE: u32 = CPU0 - 1;
const CPU_PRESENT: u32 = CPU_POSSIBLE - 1;
const CPU_OFFLINE: u32 = CPU_PRESENT - 1;
const NODE_MEMORY: u32 = CPU_OFFLINE - 1;
const VM: u32 = NODE_MEMORY - 1;
pub(super) const DROP_CACHES: u32 = VM - 1;
// The network sysctl file inode encodes both namespace and device. An
// inherited open description remains bound to the original namespace.
const NET: u32 = DROP_CACHES - 1;
const IPV4: u32 = NET - 1;
const CONF: u32 = IPV4 - 1;
const ALL: u32 = CONF - 1;
const DEFAULT: u32 = ALL - 1;
const LO: u32 = DEFAULT - 1;
const LAST_TAG: u32 = LO - 1;
const FIRST_TAG: u32 = LO - 3 * MAX_FILE_TABLES as u32;

#[derive(Clone, Copy)]
pub(super) struct NetConfig {
    tags: [i32; 3],
}
impl NetConfig {
    pub(super) const EMPTY: Self = Self { tags: [0; 3] };
}

fn net_tag(inode: u32) -> Option<(usize, usize)> {
    if !(FIRST_TAG..=LAST_TAG).contains(&inode) {
        return None;
    }
    let offset = (inode - FIRST_TAG) as usize;
    Some((offset / 3, offset % 3))
}

impl FileState {
    pub(super) fn free_network(&self) -> Result<usize> {
        // Slot zero owns the boot stack. A namespace survives its creator
        // while processes or open sysctl descriptions still refer to it.
        let mut used = [false; MAX_FILE_TABLES];
        used[0] = true;
        for p in &self.processes {
            if p.pid != 0 {
                used[p.net] = true;
            }
        }
        for f in self.files.iter().flatten() {
            if let Object::Node(ino) = f.object
                && let Some((net, _)) = net_tag(ino)
            {
                used[net] = true;
            }
        }
        used.iter().position(|u| !u).ok_or(-28)
    }

    fn scoped_sysctl(&self, inode: u32) -> u32 {
        if net_tag(inode).is_some() {
            inode + 3 * self.processes[self.active].net as u32
        } else {
            inode
        }
    }
}
const PID_FIRST: u32 = FIRST_TAG - STRIDE * (PROC_PID_MAX as u32 - 1);
const STAT: u32 = 1;
const CMDLINE: u32 = 2;
const EXE: u32 = 3;
const STATUS: u32 = 4;
const PID_MOUNTS: u32 = 5;
const CWD: u32 = 6;
const ROOT_LINK: u32 = 7;
const FD_DIR: u32 = 8;
const FDINFO_DIR: u32 = 9;
const MAPS: u32 = 10;
const MOUNTINFO: u32 = 11;
const PID_CGROUP: u32 = 12;
const NS_DIR: u32 = 13;
const NS_MNT: u32 = 14;
pub(super) const MNT_NS_INO_BASE: u32 = 0xf000_0000;
pub(super) const FD_GENERATIONS: u32 = 64;
const FD_TABLE_SPAN: u32 = MAX_FILE_TABLES as u32 * FD_GENERATIONS * MAX_FDS as u32;
const FD_ENTRY_FIRST: u32 = PID_FIRST - FD_TABLE_SPAN;
const FDINFO_ENTRY_FIRST: u32 = FD_ENTRY_FIRST - FD_TABLE_SPAN;
pub(super) const FIRST: u32 = FDINFO_ENTRY_FIRST;

const _: () = assert!(
    (MAX_FILE_TABLES as u64) * (FD_GENERATIONS as u64) * (MAX_FDS as u64) < (PID_FIRST as u64) / 2
);
const _: () = assert!(FIRST > 1 << 24);

pub(super) fn is_proc(inode: u32) -> bool {
    (FIRST..=MOUNTS).contains(&inode)
}

fn dir_inode(pid: u32) -> u32 {
    PID_FIRST + STRIDE * (pid - 1)
}

fn pid_entry(inode: u32) -> Option<(u32, u32)> {
    let index = inode.checked_sub(PID_FIRST)?;
    if inode >= FIRST_TAG {
        return None;
    }
    Some((index / STRIDE + 1, index % STRIDE))
}

fn fd_entry_inode(table: usize, generation: u8, fd: usize) -> u32 {
    FD_ENTRY_FIRST
        + (table as u32 * FD_GENERATIONS + u32::from(generation)) * MAX_FDS as u32
        + fd as u32
}

fn fdinfo_entry_inode(table: usize, generation: u8, fd: usize) -> u32 {
    FDINFO_ENTRY_FIRST
        + (table as u32 * FD_GENERATIONS + u32::from(generation)) * MAX_FDS as u32
        + fd as u32
}

pub(super) fn decode_fd_entry(inode: u32) -> Option<(usize, u8, usize)> {
    let index = inode.checked_sub(FD_ENTRY_FIRST)?;
    if inode >= PID_FIRST {
        return None;
    }
    let fd = (index % MAX_FDS as u32) as usize;
    let slot_gen = index / MAX_FDS as u32;
    let generation = (slot_gen % FD_GENERATIONS) as u8;
    let table = (slot_gen / FD_GENERATIONS) as usize;
    Some((table, generation, fd))
}

pub(super) fn decode_fdinfo_entry(inode: u32) -> Option<(usize, u8, usize)> {
    let index = inode.checked_sub(FDINFO_ENTRY_FIRST)?;
    if inode >= FD_ENTRY_FIRST {
        return None;
    }
    let fd = (index % MAX_FDS as u32) as usize;
    let slot_gen = index / MAX_FDS as u32;
    let generation = (slot_gen % FD_GENERATIONS) as u8;
    let table = (slot_gen / FD_GENERATIONS) as usize;
    Some((table, generation, fd))
}

pub(super) fn cwd_pid(inode: u32) -> Option<u32> {
    pid_entry(inode).and_then(|(pid, entry)| (entry == CWD).then_some(pid))
}

pub(super) fn root_link_pid(inode: u32) -> Option<u32> {
    pid_entry(inode).and_then(|(pid, entry)| (entry == ROOT_LINK).then_some(pid))
}

pub(super) fn is_mounts(inode: u32) -> bool {
    inode == MOUNTS || matches!(pid_entry(inode), Some((_, PID_MOUNTS)))
}

pub(super) fn maps_pid(inode: u32) -> Option<u32> {
    pid_entry(inode).and_then(|(pid, entry)| (entry == MAPS).then_some(pid))
}

fn mounts_pid(inode: u32) -> Option<u32> {
    pid_entry(inode).and_then(|(pid, entry)| (entry == PID_MOUNTS).then_some(pid))
}

pub(super) fn mountinfo_pid(inode: u32) -> Option<u32> {
    pid_entry(inode).and_then(|(pid, entry)| (entry == MOUNTINFO).then_some(pid))
}

pub(super) fn ns_mnt_pid(inode: u32) -> Option<u32> {
    pid_entry(inode).and_then(|(pid, entry)| (entry == NS_MNT).then_some(pid))
}

fn parse_fd_name(name: &[u8]) -> Option<usize> {
    if name.is_empty() || (name.len() > 1 && name[0] == b'0') {
        return None;
    }
    let mut value = 0usize;
    for &byte in name {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value
            .checked_mul(10)?
            .checked_add(usize::from(byte - b'0'))?;
    }
    (value < MAX_FDS).then_some(value)
}

pub(super) fn is_writable_sysctl(inode: u32) -> bool {
    if net_tag(inode).is_some() {
        return true;
    }
    matches!(
        inode,
        TAINTED
            | DROP_CACHES
            | PIPE_MAX_SIZE
            | PIPE_USER_PAGES_SOFT
            | LEASE_BREAK_TIME
            | INOTIFY_MAX_QUEUED
            | INOTIFY_MAX_INSTANCES
            | INOTIFY_MAX_WATCHES
    )
}

pub(super) fn pipe_max_size() -> usize {
    PIPE_MAX_SIZE_VALUE.load(Ordering::Relaxed)
}

pub(super) fn pipe_user_pages_soft() -> usize {
    PIPE_USER_PAGES_SOFT_VALUE.load(Ordering::Relaxed)
}

pub(super) fn lease_break_time() -> u64 {
    LEASE_BREAK_TIME_VALUE.load(Ordering::Relaxed) as u64
}

fn decimal(mut pid: u32, buf: &mut [u8; 10]) -> &[u8] {
    let mut start = buf.len();
    loop {
        start -= 1;
        buf[start] = b'0' + (pid % 10) as u8;
        pid /= 10;
        if pid == 0 {
            return &buf[start..];
        }
    }
}

// RV publishes executable links and needs no argv storage for LA's cmdline view.
const SLOTS: usize = MAX_FILE_TABLES;
const CMD_BYTES: usize = if cfg!(target_arch = "riscv64") {
    0
} else {
    32 * 1024
};

/// The scalar fields used by the 64-bit ports when publishing a process.
#[derive(Default)]
pub(crate) struct ProcStat {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: i32,
    pub sid: i32,
    pub state: u8,
    pub nice: i8,
    pub rt_priority: u8,
    pub cpu_ticks: [u64; 4], // utime, stime, cutime and cstime, in USER_HZ
    pub threads: usize,
    pub start_ticks: u64,
    pub comm: [u8; 15],
    pub credentials: super::Credentials,
    pub dumpable: bool,
}

impl ProcStat {
    const EMPTY: Self = Self {
        pid: 0,
        ppid: 0,
        pgid: 0,
        sid: 0,
        state: 0,
        nice: 0,
        rt_priority: 0,
        cpu_ticks: [0; 4],
        threads: 0,
        start_ticks: 0,
        comm: [0; 15],
        credentials: super::Credentials::ROOT,
        dumpable: false,
    };

    pub(crate) fn command(path: &str) -> [u8; 15] {
        let basename = path.rsplit('/').next().unwrap_or(path).as_bytes();
        let mut comm = [0; 15];
        let len = basename.len().min(comm.len());
        comm[..len].copy_from_slice(&basename[..len]);
        comm
    }

    fn write(&self, data: &mut [u8]) -> usize {
        // Write the basename as bytes: the Linux comm limit may split a UTF-8
        // code point. Fields 14 and 22 are in USER_HZ; untracked counters
        // are reported as zero.
        let mut out = StatBuffer { data, len: 0 };
        write!(out, "{} (", self.pid).unwrap();
        let len = self
            .comm
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(self.comm.len());
        out.append(&self.comm[..len]);
        // Linux stat fields 18 and 19 distinguish priority from nice.
        let priority = if self.rt_priority == 0 {
            20 + i32::from(self.nice)
        } else {
            -1 - i32::from(self.rt_priority)
        };
        write!(
            out,
            ") {} {} {} {} 0 -1 0 0 0 0 0 {} {} {} {} {} {} {} 0 {}",
            self.state as char,
            self.ppid,
            self.pgid,
            self.sid,
            self.cpu_ticks[0],
            self.cpu_ticks[1],
            self.cpu_ticks[2],
            self.cpu_ticks[3],
            priority,
            self.nice,
            self.threads,
            self.start_ticks
        )
        .unwrap();
        for field in 23..=52 {
            match field {
                38 => out.append(b" 17"),
                40 => write!(out, " {}", self.rt_priority).unwrap(),
                41 if self.rt_priority != 0 => out.append(b" 1"), // SCHED_FIFO
                _ => out.append(b" 0"),
            }
        }
        out.append(b"\n");
        out.len
    }

    fn write_status(&self, data: &mut [u8]) -> usize {
        let mut out = StatBuffer { data, len: 0 };
        out.append(b"Name:\t");
        for byte in self.comm.into_iter().take_while(|&byte| byte != 0) {
            match byte {
                b'\n' => out.append(b"\\n"),
                b'\\' => out.append(b"\\\\"),
                _ => out.append(&[byte]),
            }
        }
        let state = match self.state {
            b'R' => "R (running)",
            b'S' => "S (sleeping)",
            b'T' => "T (stopped)",
            b'Z' => "Z (zombie)",
            _ => "?", // Publishers supply one of the scheduler states above.
        };
        write!(
            out,
            "\nState:\t{state}\nTgid:\t{}\nPid:\t{}\nPPid:\t{}\n",
            self.pid, self.pid, self.ppid
        )
        .unwrap();
        let cred = &self.credentials;
        for (key, ids) in [("Uid", cred.uid), ("Gid", cred.gid)] {
            writeln!(
                out,
                "{key}:\t{}\t{}\t{}\t{}",
                ids.real, ids.effective, ids.saved, ids.fs
            )
            .unwrap();
        }
        out.append(b"Groups:\t");
        for group in cred.groups() {
            write!(out, "{group} ").unwrap();
        }
        writeln!(out, "\nThreads:\t{}", self.threads).unwrap();
        out.append(
            b"Cpus_allowed:\t1\nCpus_allowed_list:\t0\nMems_allowed:\t1\nMems_allowed_list:\t0\n",
        );
        writeln!(
            out,
            "CapInh:\t{:016x}\nCapPrm:\t{:016x}\nCapEff:\t{:016x}\nCapBnd:\t{:016x}",
            cred.inheritable, cred.permitted, cred.effective, cred.bounding
        )
        .unwrap();
        out.len
    }
}

struct Process {
    stat: ProcStat,
    argv: [u8; CMD_BYTES],
    argv_len: usize,
}

impl Process {
    const EMPTY: Self = Self {
        stat: ProcStat::EMPTY,
        argv: [0; CMD_BYTES],
        argv_len: 0,
    };
}

struct StatBuffer<'a> {
    data: &'a mut [u8],
    len: usize,
}

// Stream bytes from a generated proc file at the open description's offset.
pub(super) struct ProcOutput<'a> {
    pub(super) offset: u64,
    pub(super) output: &'a mut [u8],
    pub(super) len: usize,
}

impl ProcOutput<'_> {
    pub(super) fn append(&mut self, bytes: &[u8]) {
        let skip = self.offset.min(bytes.len() as u64) as usize;
        self.offset -= skip as u64;
        let count = (bytes.len() - skip).min(self.output.len() - self.len);
        self.output[self.len..self.len + count].copy_from_slice(&bytes[skip..skip + count]);
        self.len += count;
    }
}

impl Write for ProcOutput<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.append(text.as_bytes());
        Ok(())
    }
}

impl StatBuffer<'_> {
    fn append(&mut self, bytes: &[u8]) {
        let end = self.len + bytes.len();
        self.data[self.len..end].copy_from_slice(bytes);
        self.len = end;
    }
}

impl fmt::Write for StatBuffer<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.append(text.as_bytes());
        Ok(())
    }
}

// The LA scheduler keeps zombie task slots after the corresponding file table
// is released. Track executable inode references by file-table slot; join the
// two views by PID when exposing proc directory entries.
#[derive(Clone, Copy, Default)]
struct RunningImage {
    pid: u32,
    exe: Option<ExecIdentity>,
    interpreter: Option<ExecIdentity>,
}
impl RunningImage {
    const EMPTY: Self = Self {
        pid: 0,
        exe: None,
        interpreter: None,
    };

    fn objects(&self) -> impl Iterator<Item = ExecIdentity> + use<> {
        [self.exe, self.interpreter].into_iter().flatten()
    }
}
pub(super) struct Processes {
    supervisor: Process,
    tasks: [Process; SLOTS],
    images: [RunningImage; MAX_FILE_TABLES],
    image_end: usize,
}

impl Processes {
    pub(super) const EMPTY: Self = Self {
        supervisor: Process::EMPTY,
        tasks: [const { Process::EMPTY }; SLOTS],
        images: [RunningImage::EMPTY; MAX_FILE_TABLES],
        image_end: 0,
    };

    pub(super) fn reset(&mut self) {
        self.images.fill(RunningImage::EMPTY);
        self.image_end = 0;
        for task in &mut self.tasks {
            task.stat = ProcStat::EMPTY;
            task.argv_len = 0;
        }
        PIPE_MAX_SIZE_VALUE.store(DEFAULT_PIPE_MAX_SIZE, Ordering::Relaxed);
        PIPE_USER_PAGES_SOFT_VALUE.store(DEFAULT_PIPE_USER_PAGES_SOFT, Ordering::Relaxed);
        LEASE_BREAK_TIME_VALUE.store(DEFAULT_LEASE_BREAK_TIME, Ordering::Relaxed);
    }

    fn task(&self, pid: u32) -> Result<&Process> {
        self.processes()
            .find(|p| p.stat.pid == pid && pid != 0)
            .ok_or(ENOENT)
    }

    fn processes(&self) -> impl Iterator<Item = &Process> {
        core::iter::once(&self.supervisor).chain(self.tasks.iter())
    }

    fn has_cmdline(&self, task: &Process) -> bool {
        CMD_BYTES != 0 || task.stat.pid == self.supervisor.stat.pid
    }

    fn has_pid(&self, pid: u32) -> bool {
        pid != 0
            && (self.processes().any(|p| p.stat.pid == pid)
                || self.images[..self.image_end].iter().any(|p| p.pid == pid))
    }

    pub(super) fn lookup(
        &self,
        parent: u32,
        name: &[u8],
        has_memory: bool,
        current_pid: u32,
        has_table_pid: impl Fn(u32) -> bool,
    ) -> Result<u32> {
        // 目录查询可能早于下一次进程快照刷新。这里还接受调用者从活动表
        // 确认的 PID，数字目录和 self 采用同一判断。
        let live_pid = |pid: u32| self.has_pid(pid) || has_table_pid(pid);
        if parent == ROOT {
            return match name {
                b".." => Ok(ext4::ROOT),
                b"mounts" => Ok(MOUNTS),
                b"cpuinfo" => Ok(CPUINFO),
                b"version" => Ok(VERSION),
                b"filesystems" => Ok(FILESYSTEMS),
                b"cgroups" => Ok(CGROUPS),
                b"sys" => Ok(SYS),
                b"self" if live_pid(current_pid) => Ok(SELF),
                b"meminfo" if has_memory => Ok(MEMINFO),
                [b'1'..=b'9', ..] => {
                    let pid = core::str::from_utf8(name)
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .ok_or(ENOENT)?;
                    live_pid(pid).then(|| dir_inode(pid)).ok_or(ENOENT)
                }
                _ => Err(ENOENT),
            };
        }
        if parent == BOOT {
            return match name {
                b".." => Ok(ext4::ROOT),
                _ if name == BOOT_CONFIG_NAME => Ok(BOOT_CONFIG),
                _ => Err(ENOENT),
            };
        }
        if parent == SYSFS_ROOT {
            return match name {
                b".." => Ok(ext4::ROOT),
                b"block" => Ok(SYSFS_BLOCK),
                b"devices" => Ok(DEVICES),
                _ => Err(ENOENT),
            };
        }
        if matches!(parent, DEVICES | SYSTEM | CPU | CPU0 | NODE) {
            return match (parent, name) {
                (DEVICES, b"..") => Ok(SYSFS_ROOT),
                (DEVICES, b"system") => Ok(SYSTEM),
                (SYSTEM, b"..") => Ok(DEVICES),
                (SYSTEM, b"cpu") => Ok(CPU),
                (SYSTEM, b"node") => Ok(NODE),
                (CPU | NODE, b"..") => Ok(SYSTEM),
                (CPU, b"cpu0") => Ok(CPU0),
                (CPU0, b"..") => Ok(CPU),
                (CPU, b"online") => Ok(CPU_ONLINE),
                (CPU, b"possible") => Ok(CPU_POSSIBLE),
                (CPU, b"present") => Ok(CPU_PRESENT),
                (CPU, b"offline") => Ok(CPU_OFFLINE),
                (NODE, b"has_normal_memory") => Ok(NODE_MEMORY),
                _ => Err(ENOENT),
            };
        }
        if parent == SYSFS_BLOCK {
            return match name {
                b".." => Ok(SYSFS_ROOT),
                b"loop0" => Ok(SYSFS_LOOP_DIR_FIRST),
                b"loop1" => Ok(SYSFS_LOOP_DIR_FIRST + 1),
                b"loop2" => Ok(SYSFS_LOOP_DIR_FIRST + 2),
                b"loop3" => Ok(SYSFS_LOOP_DIR_FIRST + 3),
                _ => Err(ENOENT),
            };
        }
        if let Some(idx) = sysfs_loop_dir_index(parent) {
            return match name {
                b".." => Ok(SYSFS_BLOCK),
                b"stat" => Ok(SYSFS_LOOP_STAT_FIRST + idx as u32),
                _ => Err(ENOENT),
            };
        }
        if parent == LIB_DIR {
            return match name {
                b".." => Ok(ext4::ROOT),
                b"modules" => Ok(LIB_MODULES),
                _ => Err(ENOENT),
            };
        }
        if parent == LIB_MODULES {
            return match name {
                b".." => Ok(LIB_DIR),
                _ if name == RELEASE_NAME => Ok(LIB_MODULES_REL),
                _ => Err(ENOENT),
            };
        }
        if parent == LIB_MODULES_REL {
            return match name {
                b".." => Ok(LIB_MODULES),
                b"modules.builtin" => Ok(LIB_MODULES_BUILTIN),
                b"modules.dep" => Ok(LIB_MODULES_DEP),
                _ => Err(ENOENT),
            };
        }
        if parent == SYS {
            return match name {
                b".." => Ok(ROOT),
                b"kernel" => Ok(KERNEL),
                b"fs" => Ok(FS),
                b"vm" => Ok(VM),
                b"net" => Ok(NET),
                _ => Err(ENOENT),
            };
        }
        if (LO..=NET).contains(&parent) {
            return match (parent, name) {
                (NET, b"..") => Ok(SYS),
                (NET, b"ipv4") => Ok(IPV4),
                (IPV4, b"..") => Ok(NET),
                (IPV4, b"conf") => Ok(CONF),
                (CONF, b"..") => Ok(IPV4),
                (CONF, b"all") => Ok(ALL),
                (CONF, b"default") => Ok(DEFAULT),
                (CONF, b"lo") => Ok(LO),
                (LO..=ALL, b"..") => Ok(CONF),
                (LO..=ALL, b"tag") => Ok(FIRST_TAG + (ALL - parent)),
                _ => Err(ENOENT),
            };
        }
        if parent == VM {
            return match name {
                b".." => Ok(SYS),
                b"drop_caches" => Ok(DROP_CACHES),
                _ => Err(ENOENT),
            };
        }
        if parent == KERNEL {
            return match name {
                b".." => Ok(SYS),
                b"pid_max" => Ok(PID_MAX),
                b"tainted" => Ok(TAINTED),
                _ => Err(ENOENT),
            };
        }
        if parent == FS {
            return match name {
                b".." => Ok(SYS),
                b"pipe-max-size" => Ok(PIPE_MAX_SIZE),
                b"pipe-user-pages-soft" => Ok(PIPE_USER_PAGES_SOFT),
                b"lease-break-time" => Ok(LEASE_BREAK_TIME),
                b"inotify" => Ok(INOTIFY_DIR),
                _ => Err(ENOENT),
            };
        }
        if parent == INOTIFY_DIR {
            return match name {
                b".." => Ok(FS),
                b"max_queued_events" => Ok(INOTIFY_MAX_QUEUED),
                b"max_user_instances" => Ok(INOTIFY_MAX_INSTANCES),
                b"max_user_watches" => Ok(INOTIFY_MAX_WATCHES),
                _ => Err(ENOENT),
            };
        }
        // lookup's caller already resolved the parent to a live directory.
        let (pid, entry) = pid_entry(parent).ok_or(ENOENT)?;
        if entry == NS_DIR && has_table_pid(pid) {
            return match name {
                b".." => Ok(dir_inode(pid)),
                b"mnt" => Ok(dir_inode(pid) + NS_MNT),
                _ => Err(ENOENT),
            };
        }
        if entry != 0 {
            return Err(ENOENT);
        }
        match name {
            b".." => Ok(ROOT),
            b"exe" if self.executable(parent + EXE).is_some() => Ok(parent + EXE),
            b"mounts" => Ok(parent + PID_MOUNTS),
            b"cwd" if has_table_pid(pid) => Ok(parent + CWD),
            b"root" if live_pid(pid) => Ok(parent + ROOT_LINK),
            b"fd" if has_table_pid(pid) => Ok(parent + FD_DIR),
            b"fdinfo" if has_table_pid(pid) => Ok(parent + FDINFO_DIR),
            b"maps" if has_table_pid(pid) => Ok(parent + MAPS),
            b"mountinfo" if has_table_pid(pid) => Ok(parent + MOUNTINFO),
            b"cgroup" if has_table_pid(pid) => Ok(parent + PID_CGROUP),
            b"ns" if has_table_pid(pid) => Ok(parent + NS_DIR),
            b"stat" | b"status" | b"cmdline"
                if self.task(pid).is_ok_and(|task| {
                    task.stat.state != 0 && (name != b"cmdline" || self.has_cmdline(task))
                }) =>
            {
                Ok(parent
                    + match name {
                        b"stat" => STAT,
                        b"status" => STATUS,
                        _ => CMDLINE,
                    })
            }
            _ => Err(ENOENT),
        }
    }

    pub(super) fn dir_name<'a>(
        &self,
        inode: u32,
        buf: &'a mut [u8; 10],
        has_table_pid: impl Fn(u32) -> bool,
    ) -> Result<(&'a [u8], u32)> {
        match inode {
            ROOT => return Ok((b"proc", ext4::ROOT)),
            SYSFS_ROOT => return Ok((b"sys", ext4::ROOT)),
            DEVICES => return Ok((b"devices", SYSFS_ROOT)),
            SYSTEM => return Ok((b"system", DEVICES)),
            CPU => return Ok((b"cpu", SYSTEM)),
            CPU0 => return Ok((b"cpu0", CPU)),
            CPU_ONLINE => return Ok((b"online", CPU)),
            CPU_POSSIBLE => return Ok((b"possible", CPU)),
            CPU_PRESENT => return Ok((b"present", CPU)),
            CPU_OFFLINE => return Ok((b"offline", CPU)),
            NODE => return Ok((b"node", SYSTEM)),
            SYS => return Ok((b"sys", ROOT)),
            KERNEL => return Ok((b"kernel", SYS)),
            FS => return Ok((b"fs", SYS)),
            VM => return Ok((b"vm", SYS)),
            NET => return Ok((b"net", SYS)),
            IPV4 => return Ok((b"ipv4", NET)),
            CONF => return Ok((b"conf", IPV4)),
            ALL => return Ok((b"all", CONF)),
            DEFAULT => return Ok((b"default", CONF)),
            LO => return Ok((b"lo", CONF)),
            INOTIFY_DIR => return Ok((b"inotify", FS)),
            _ => {}
        }
        let (pid, entry) = pid_entry(inode).ok_or(ENOENT)?;
        if !(self.has_pid(pid) || has_table_pid(pid)) {
            return Err(ENOENT);
        }
        match entry {
            0 => Ok((decimal(pid, buf), ROOT)),
            FD_DIR if has_table_pid(pid) => Ok((b"fd", dir_inode(pid))),
            FDINFO_DIR if has_table_pid(pid) => Ok((b"fdinfo", dir_inode(pid))),
            NS_DIR if has_table_pid(pid) => Ok((b"ns", dir_inode(pid))),
            _ => Err(ENOENT),
        }
    }

    pub(super) fn executable(&self, inode: u32) -> Option<ExecIdentity> {
        let (pid, entry) = pid_entry(inode)?;
        if entry != EXE {
            return None;
        }
        self.images[..self.image_end]
            .iter()
            .find(|image| image.pid == pid)?
            .exe
    }

    // 同一个 /proc/self 由不同进程读取时应得到各自的目标。这里使用本次
    // 访问者的 PID，不能在枚举目录时就将结果固定为当时的调用者。
    pub(super) fn self_target(
        &self,
        inode: u32,
        current_pid: u32,
        has_live_pid: bool,
        output: &mut [u8],
    ) -> Option<Result<usize>> {
        if inode != SELF {
            return None;
        }
        let mut number = [0; 10];
        if !has_live_pid {
            return Some(Err(ENOENT));
        }
        let value = decimal(current_pid, &mut number);
        Some(
            output
                .get_mut(..value.len())
                .ok_or(ENAMETOOLONG)
                .map(|dst| {
                    dst.copy_from_slice(value);
                    value.len()
                }),
        )
    }

    // Avoid copying two full identities (including the name buffers)
    // for every unused task on each open for write and dentry release.
    // 主程序和动态解释器都能让底层对象保持存活。检查挂载、目录项和执行
    // 写入冲突时共用这一遍历，防止只考虑主程序而提前回收解释器。
    fn live_objects(&self) -> impl Iterator<Item = &ExecIdentity> {
        self.images[..self.image_end]
            .iter()
            .flat_map(|img| img.exe.iter().chain(img.interpreter.iter()))
    }

    pub(super) fn keeps_mount(&self, id: u32) -> bool {
        self.live_objects().any(|exe| exe.mount == id)
    }

    pub(super) fn keeps_image(&self, check: impl Fn(u32) -> bool) -> bool {
        self.live_objects().any(|exe| check(exe.inode))
    }

    pub(super) fn keeps_exec(&self, check: impl Fn(&ExecIdentity) -> bool) -> bool {
        self.live_objects().any(check)
    }

    pub(super) fn keeps_dentry(&self, entry: super::ram::Entry) -> bool {
        self.live_objects().any(|exe| exe.entry == Some(entry))
    }

    pub(super) fn inherit_executable(&mut self, parent: usize, child: usize, pid: usize) {
        self.images[child] = self.images[parent];
        if self.images[child].exe.is_some() {
            self.image_end = self.image_end.max(child + 1);
        }
        self.bind_executable(child, pid);
    }

    pub(super) fn bind_executable(&mut self, slot: usize, pid: usize) {
        if self.images[slot].exe.is_some() && (1..PROC_PID_MAX).contains(&pid) {
            self.images[slot].pid = pid as u32;
        }
    }

    pub(super) fn drop_executable(
        &mut self,
        slot: usize,
    ) -> impl Iterator<Item = ExecIdentity> + use<> {
        let previous = core::mem::replace(&mut self.images[slot], RunningImage::EMPTY);
        while self.image_end > 0 && self.images[self.image_end - 1].exe.is_none() {
            self.image_end -= 1;
        }
        previous.objects()
    }

    pub(super) fn image_mapping(
        &self,
        table: usize,
        object: super::maps::MapObject,
    ) -> Option<ExecIdentity> {
        match object {
            super::maps::MapObject::Executable => self.images[table].exe,
            super::maps::MapObject::Interpreter => self.images[table].interpreter,
            _ => None,
        }
    }

    pub(super) fn metadata(
        &self,
        inode: u32,
        has_table_pid: impl Fn(u32) -> bool,
    ) -> Result<Metadata> {
        let (mode, links, size) = match inode {
            ROOT => (0o40555, 3, 0),
            SYS => (0o40555, 6, 0),
            NET | IPV4 | CPU => (0o40555, 3, 0),
            CONF => (0o40555, 5, 0),
            LO..=ALL => (0o40555, 2, 0),
            FIRST_TAG..=LAST_TAG => (0o100644, 1, 0),
            DROP_CACHES => (0o100200, 1, 0),
            DEVICES | SYSTEM | CPU0 | NODE | KERNEL | FS | VM | INOTIFY_DIR | BOOT | SYSFS_ROOT
            | SYSFS_BLOCK | LIB_DIR | LIB_MODULES | LIB_MODULES_REL => (0o40555, 2, 0),
            _ if sysfs_loop_dir_index(inode).is_some() => (0o40555, 2, 0),
            _ if sysfs_loop_stat_index(inode).is_some() => (0o100444, 1, 0),
            // sysfs exposes a page-sized text attribute. Readers still
            // stop at the actual end, including sendfile and splice.
            CPU_ONLINE | CPU_POSSIBLE | CPU_PRESENT | CPU_OFFLINE => (0o100444, 1, 4096),
            CGROUPS | NODE_MEMORY | MOUNTS | MEMINFO | PID_MAX | CPUINFO | VERSION
            | FILESYSTEMS => (0o100444, 1, 0),
            BOOT_CONFIG => (0o100444, 1, KERNEL_CONFIG_TEXT.len() as u64),
            LIB_MODULES_BUILTIN => (0o100444, 1, MODULES_BUILTIN_TEXT.len() as u64),
            LIB_MODULES_DEP => (0o100444, 1, 0),
            TAINTED
            | PIPE_MAX_SIZE
            | PIPE_USER_PAGES_SOFT
            | LEASE_BREAK_TIME
            | INOTIFY_MAX_QUEUED
            | INOTIFY_MAX_INSTANCES
            | INOTIFY_MAX_WATCHES => (0o100644, 1, 0),
            SELF => (0o120777, 1, 0),
            _ if self.executable(inode).is_some() => (0o120777, 1, 0),
            _ => {
                let (pid, entry) = pid_entry(inode).ok_or(ENOENT)?;
                let has_table = has_table_pid(pid);
                let live = self.has_pid(pid) || has_table;
                if entry == 0 && live {
                    (0o40555, 2, 0)
                } else if matches!(entry, FD_DIR | FDINFO_DIR) && has_table {
                    (0o40500, 2, 0)
                } else if entry == NS_DIR && has_table {
                    (0o40511, 2, 0)
                } else if (matches!(entry, CWD | NS_MNT) && has_table)
                    || (entry == ROOT_LINK && live)
                {
                    (0o120777, 1, 0)
                } else if (entry == PID_MOUNTS && live)
                    || (matches!(entry, MAPS | MOUNTINFO | PID_CGROUP) && has_table)
                    || self.task(pid).is_ok_and(|task| {
                        task.stat.state != 0
                            && match entry {
                                STAT | STATUS => true,
                                CMDLINE => self.has_cmdline(task),
                                _ => false,
                            }
                    })
                {
                    (0o100444, 1, 0) // Linux proc process files report st_size 0.
                } else {
                    return Err(ENOENT);
                }
            }
        };
        Ok(Metadata {
            inode,
            mode,
            size,
            uid: 0,
            gid: 0,
            rdev: 0,
            links,
            blocks: 0,
            atime: (0, 0),
            mtime: (0, 0),
            ctime: (0, 0),
        })
    }

    // 合成文件也遵循普通文件的偏移语义。用户可能用多个小缓冲区连续读取，
    // 输出从本次 offset 继续，不能在每次 read 时都从字段首字节开始。
    pub(super) fn read(
        &self,
        inode: u32,
        offset: u64,
        output: &mut [u8],
        memory: impl FnOnce() -> super::memory::MemoryPages,
    ) -> Result<usize> {
        if inode == DROP_CACHES {
            return Err(-13);
        }
        if inode == BOOT_CONFIG {
            let rest = KERNEL_CONFIG_TEXT
                .get(offset as usize..)
                .unwrap_or_default();
            let count = rest.len().min(output.len());
            output[..count].copy_from_slice(&rest[..count]);
            return Ok(count);
        }
        if inode == LIB_MODULES_BUILTIN {
            let rest = MODULES_BUILTIN_TEXT
                .get(offset as usize..)
                .unwrap_or_default();
            let count = rest.len().min(output.len());
            output[..count].copy_from_slice(&rest[..count]);
            return Ok(count);
        }
        if inode == LIB_MODULES_DEP {
            return Ok(0);
        }
        if let Some(idx) = sysfs_loop_stat_index(inode) {
            let (wr_ios, wr_sectors) = super::loopdev::write_stats(idx);
            let mut text = [0u8; 128];
            let mut out = StatBuffer {
                data: &mut text,
                len: 0,
            };
            writeln!(
                out,
                "0 0 0 0 {wr_ios} 0 {wr_sectors} {wr_ios} 0 {wr_ios} {wr_ios}"
            )
            .unwrap();
            let len = out.len;
            let rest = text[..len].get(offset as usize..).unwrap_or_default();
            let count = rest.len().min(output.len());
            output[..count].copy_from_slice(&rest[..count]);
            return Ok(count);
        }
        let mut text = [0; 1024]; // Includes all 32 supplementary IDs at ten digits each.
        let data = if matches!(
            inode,
            MEMINFO
                | CPUINFO
                | VERSION
                | FILESYSTEMS
                | CPU_ONLINE
                | CPU_POSSIBLE
                | CPU_PRESENT
                | CPU_OFFLINE
                | NODE_MEMORY
                | PID_MAX
                | TAINTED
                | PIPE_MAX_SIZE
                | PIPE_USER_PAGES_SOFT
                | LEASE_BREAK_TIME
                | INOTIFY_MAX_QUEUED
                | INOTIFY_MAX_INSTANCES
                | INOTIFY_MAX_WATCHES
        ) {
            let mut out = StatBuffer {
                data: &mut text,
                len: 0,
            };
            match inode {
                MEMINFO => memory().write_meminfo(&mut out),
                CPUINFO => write_cpuinfo(&mut out),
                CPU_ONLINE | CPU_POSSIBLE | CPU_PRESENT | NODE_MEMORY => writeln!(out, "0"),
                CPU_OFFLINE => writeln!(out),
                VERSION => {
                    let rel = core::str::from_utf8(RELEASE_NAME).unwrap_or("0.1.0");
                    let ver =
                        core::str::from_utf8(crate::linux_process_abi::UTS_VERSION).unwrap_or("");
                    writeln!(out, "Linux version {rel} (rustc) #1 SMP {ver}")
                }
                FILESYSTEMS => write!(
                    out,
                    "nodev\tproc\nnodev\ttmpfs\nnodev\toverlay\nnodev\tcgroup\nnodev\tcgroup2\n\text4\n\text2\n\tvfat\n"
                ),
                PID_MAX => writeln!(out, "{PROC_PID_MAX}"),
                PIPE_MAX_SIZE => writeln!(out, "{}", pipe_max_size()),
                PIPE_USER_PAGES_SOFT => {
                    writeln!(
                        out,
                        "{}",
                        PIPE_USER_PAGES_SOFT_VALUE.load(Ordering::Relaxed)
                    )
                }
                LEASE_BREAK_TIME => writeln!(out, "{}", lease_break_time()),
                INOTIFY_MAX_QUEUED => writeln!(out, "{}", super::inotify::max_queued_events()),
                INOTIFY_MAX_INSTANCES => writeln!(out, "{}", super::inotify::max_user_instances()),
                INOTIFY_MAX_WATCHES => writeln!(out, "{}", super::inotify::max_user_watches()),
                _ => writeln!(out, "{}", TAINT.load(Ordering::Relaxed)),
            }
            .unwrap();
            let len = out.len;
            &text[..len]
        } else if matches!(
            inode,
            ROOT | SYS | KERNEL | FS | VM | INOTIFY_DIR | LO
                ..=NET | BOOT | SYSFS_ROOT | SYSFS_BLOCK | LIB_DIR | LIB_MODULES | LIB_MODULES_REL
        ) || matches!(inode, DEVICES | SYSTEM | CPU | CPU0 | NODE)
            || sysfs_loop_dir_index(inode).is_some()
        {
            return Err(EISDIR);
        } else {
            let (pid, entry) = pid_entry(inode).ok_or(ENOENT)?;
            let task = self.task(pid)?;
            match entry {
                STAT => {
                    let len = task.stat.write(&mut text);
                    &text[..len]
                }
                STATUS => {
                    let len = task.stat.write_status(&mut text);
                    &text[..len]
                }
                CMDLINE if task.stat.state == b'Z' => &[][..],
                CMDLINE => &task.argv[..task.argv_len],
                _ => return Err(EISDIR),
            }
        };
        let rest = data.get(offset as usize..).unwrap_or_default();
        let count = rest.len().min(output.len());
        output[..count].copy_from_slice(&rest[..count]);
        Ok(count)
    }

    pub(super) fn entries(
        &self,
        dir: u32,
        mut next: u64,
        has_memory: bool,
        current_pid: u32,
        table_pids: &[u32],
        mut emit: impl FnMut(u32, u8, &[u8], u64) -> bool,
    ) -> u64 {
        let has_table_pid = |pid: u32| pid != 0 && table_pids.contains(&pid);
        let task = pid_entry(dir)
            .and_then(|(pid, entry)| (entry == 0).then(|| self.task(pid).ok()).flatten());
        let has_table = pid_entry(dir).is_some_and(|(pid, entry)| entry == 0 && has_table_pid(pid));
        let entries: &[(u32, u8, &[u8], bool)] = if dir == ROOT {
            &[
                (ROOT, 4, b".", true),
                (ext4::ROOT, 4, b"..", true),
                (MOUNTS, 8, b"mounts", true),
                (SYS, 4, b"sys", true),
                (MEMINFO, 8, b"meminfo", has_memory),
                (
                    SELF,
                    10,
                    b"self",
                    self.has_pid(current_pid) || has_table_pid(current_pid),
                ),
                (CPUINFO, 8, b"cpuinfo", true),
                (VERSION, 8, b"version", true),
                (FILESYSTEMS, 8, b"filesystems", true),
                (CGROUPS, 8, b"cgroups", true),
            ]
        } else if dir == BOOT {
            &[
                (BOOT, 4, b".", true),
                (ext4::ROOT, 4, b"..", true),
                (BOOT_CONFIG, 8, BOOT_CONFIG_NAME, true),
            ]
        } else if dir == LIB_DIR {
            &[
                (LIB_DIR, 4, b".", true),
                (ext4::ROOT, 4, b"..", true),
                (LIB_MODULES, 4, b"modules", true),
            ]
        } else if dir == LIB_MODULES {
            &[
                (LIB_MODULES, 4, b".", true),
                (LIB_DIR, 4, b"..", true),
                (LIB_MODULES_REL, 4, RELEASE_NAME, true),
            ]
        } else if dir == LIB_MODULES_REL {
            &[
                (LIB_MODULES_REL, 4, b".", true),
                (LIB_MODULES, 4, b"..", true),
                (LIB_MODULES_BUILTIN, 8, b"modules.builtin", true),
                (LIB_MODULES_DEP, 8, b"modules.dep", true),
            ]
        } else if dir == SYSFS_ROOT {
            &[
                (SYSFS_ROOT, 4, b".", true),
                (ext4::ROOT, 4, b"..", true),
                (SYSFS_BLOCK, 4, b"block", true),
                (DEVICES, 4, b"devices", true),
            ]
        } else if dir == DEVICES {
            &[
                (DEVICES, 4, b".", true),
                (SYSFS_ROOT, 4, b"..", true),
                (SYSTEM, 4, b"system", true),
            ]
        } else if dir == SYSTEM {
            &[
                (SYSTEM, 4, b".", true),
                (DEVICES, 4, b"..", true),
                (CPU, 4, b"cpu", true),
                (NODE, 4, b"node", true),
            ]
        } else if dir == CPU {
            &[
                (CPU, 4, b".", true),
                (SYSTEM, 4, b"..", true),
                (CPU_ONLINE, 8, b"online", true),
                (CPU0, 4, b"cpu0", true),
                (CPU_POSSIBLE, 8, b"possible", true),
                (CPU_PRESENT, 8, b"present", true),
                (CPU_OFFLINE, 8, b"offline", true),
            ]
        } else if dir == CPU0 {
            &[(CPU0, 4, b".", true), (CPU, 4, b"..", true)]
        } else if dir == NODE {
            &[
                (NODE, 4, b".", true),
                (SYSTEM, 4, b"..", true),
                (NODE_MEMORY, 8, b"has_normal_memory", true),
            ]
        } else if dir == SYSFS_BLOCK {
            &[
                (SYSFS_BLOCK, 4, b".", true),
                (SYSFS_ROOT, 4, b"..", true),
                (SYSFS_LOOP_DIR_FIRST, 4, b"loop0", true),
                (SYSFS_LOOP_DIR_FIRST + 1, 4, b"loop1", true),
                (SYSFS_LOOP_DIR_FIRST + 2, 4, b"loop2", true),
                (SYSFS_LOOP_DIR_FIRST + 3, 4, b"loop3", true),
            ]
        } else if let Some(idx) = sysfs_loop_dir_index(dir) {
            let stat_ino = SYSFS_LOOP_STAT_FIRST + idx as u32;
            let fixed = [
                (dir, 4u8, b".".as_slice()),
                (SYSFS_BLOCK, 4, b".."),
                (stat_ino, 8, b"stat"),
            ];
            for (i, &(ino, kind, name)) in fixed.iter().enumerate() {
                let cookie = i as u64 + 1;
                if cookie <= next {
                    continue;
                }
                if !emit(ino, kind, name, cookie) {
                    return next;
                }
                next = cookie;
            }
            return next;
        } else if dir == SYS {
            &[
                (SYS, 4, b".", true),
                (ROOT, 4, b"..", true),
                (KERNEL, 4, b"kernel", true),
                (FS, 4, b"fs", true),
                (VM, 4, b"vm", true),
                (NET, 4, b"net", true),
            ]
        } else if dir == NET {
            &[
                (NET, 4, b".", true),
                (SYS, 4, b"..", true),
                (IPV4, 4, b"ipv4", true),
            ]
        } else if dir == IPV4 {
            &[
                (IPV4, 4, b".", true),
                (NET, 4, b"..", true),
                (CONF, 4, b"conf", true),
            ]
        } else if dir == CONF {
            &[
                (CONF, 4, b".", true),
                (IPV4, 4, b"..", true),
                (ALL, 4, b"all", true),
                (DEFAULT, 4, b"default", true),
                (LO, 4, b"lo", true),
            ]
        } else if (LO..=ALL).contains(&dir) {
            &[
                (dir, 4, b".", true),
                (CONF, 4, b"..", true),
                (FIRST_TAG + (ALL - dir), 8, b"tag", true),
            ]
        } else if dir == VM {
            &[
                (VM, 4, b".", true),
                (SYS, 4, b"..", true),
                (DROP_CACHES, 8, b"drop_caches", true),
            ]
        } else if dir == KERNEL {
            &[
                (KERNEL, 4, b".", true),
                (SYS, 4, b"..", true),
                (PID_MAX, 8, b"pid_max", true),
                (TAINTED, 8, b"tainted", true),
            ]
        } else if dir == FS {
            &[
                (FS, 4, b".", true),
                (SYS, 4, b"..", true),
                (PIPE_MAX_SIZE, 8, b"pipe-max-size", true),
                (PIPE_USER_PAGES_SOFT, 8, b"pipe-user-pages-soft", true),
                (LEASE_BREAK_TIME, 8, b"lease-break-time", true),
                (INOTIFY_DIR, 4, b"inotify", true),
            ]
        } else if dir == INOTIFY_DIR {
            &[
                (INOTIFY_DIR, 4, b".", true),
                (FS, 4, b"..", true),
                (INOTIFY_MAX_QUEUED, 8, b"max_queued_events", true),
                (INOTIFY_MAX_INSTANCES, 8, b"max_user_instances", true),
                (INOTIFY_MAX_WATCHES, 8, b"max_user_watches", true),
            ]
        } else if let Some((pid, NS_DIR)) = pid_entry(dir) {
            let parent = dir_inode(pid);
            let ns_entries = [
                (dir, 4u8, b".".as_slice(), true),
                (parent, 4, b"..", true),
                (parent + NS_MNT, 10, b"mnt", has_table_pid(pid)),
            ];
            for (i, &(inode, kind, name, enabled)) in
                ns_entries.iter().enumerate().skip(next as usize)
            {
                let cookie = i as u64 + 1;
                if enabled && !emit(inode, kind, name, cookie) {
                    return next;
                }
                next = cookie;
            }
            return next;
        } else {
            &[
                (dir, 4, b".", true),
                (ROOT, 4, b"..", true),
                (
                    dir + STAT,
                    8,
                    b"stat",
                    task.is_some_and(|t| t.stat.state != 0),
                ),
                (
                    dir + CMDLINE,
                    8,
                    b"cmdline",
                    task.is_some_and(|t| t.stat.state != 0 && self.has_cmdline(t)),
                ),
                (dir + EXE, 10, b"exe", self.executable(dir + EXE).is_some()),
                (
                    dir + STATUS,
                    8,
                    b"status",
                    task.is_some_and(|t| t.stat.state != 0),
                ),
                (dir + PID_MOUNTS, 8, b"mounts", true),
                (dir + CWD, 10, b"cwd", has_table),
                (dir + ROOT_LINK, 10, b"root", true),
                (dir + FD_DIR, 4, b"fd", has_table),
                (dir + FDINFO_DIR, 4, b"fdinfo", has_table),
                (dir + MAPS, 8, b"maps", has_table),
                (dir + MOUNTINFO, 8, b"mountinfo", has_table),
                (dir + PID_CGROUP, 8, b"cgroup", has_table),
                (dir + NS_DIR, 4, b"ns", has_table),
            ]
        };
        for (i, &(inode, kind, name, enabled)) in entries.iter().enumerate().skip(next as usize) {
            let cookie = i as u64 + 1;
            if enabled && !emit(inode, kind, name, cookie) {
                return next;
            }
            next = cookie;
        }
        if dir == ROOT {
            // Cookies follow PIDs, not recyclable task slots. A short getdents
            // can resume even if a process exits between the two reads.
            let base = entries.len() as u64;
            while let Some(pid) = self
                .processes()
                .map(|p| p.stat.pid)
                .chain(self.images[..self.image_end].iter().map(|p| p.pid))
                .chain(table_pids.iter().copied())
                .filter(|&pid| pid != 0 && base + u64::from(pid) > next)
                .min()
            {
                let cookie = base + u64::from(pid);
                if !emit(dir_inode(pid), 4, decimal(pid, &mut [0; 10]), cookie) {
                    break;
                }
                next = cookie;
            }
        }
        next
    }
}

fn write_cpuinfo(out: &mut impl Write) -> fmt::Result {
    #[cfg(target_arch = "riscv64")]
    return crate::device_tree::write_cpuinfo(out);
    #[cfg(target_arch = "loongarch64")]
    return crate::la::constant_clock::write_cpuinfo(out);
    #[cfg(not(any(target_arch = "riscv64", target_arch = "loongarch64")))]
    {
        let _ = out;
        Ok(())
    }
}

/// Store a complete numeric sysctl value from the suite's root process.
pub(super) fn write_sysctl<U: super::User>(
    inode: u32,
    ptr: usize,
    len: usize,
    offset: u64,
    networks: &mut [NetConfig; MAX_FILE_TABLES],
) -> Result<(usize, u8)> {
    // A numeric sysctl consumes a whole value at the start of the file.
    let mut buf = [0; 64];
    if offset != 0 || len > buf.len() {
        return Err(super::EINVAL);
    }
    U::load(ptr, &mut buf[..len])?;
    if let Some((net, dev)) = net_tag(inode) {
        networks[net].tags[dev] = core::str::from_utf8(&buf[..len])
            .ok()
            .and_then(|s| s.trim_ascii().parse::<i32>().ok())
            .ok_or(super::EINVAL)?;
        return Ok((len, 0));
    }
    let value = core::str::from_utf8(&buf[..len])
        .ok()
        .and_then(|text| text.trim_ascii().parse::<usize>().ok())
        .ok_or(super::EINVAL)?;
    match inode {
        DROP_CACHES => match value {
            1..=3 => return Ok((len, value as u8)),
            4 => return Err(-95),
            _ => return Err(super::EINVAL),
        },
        TAINTED => {
            TAINT.fetch_or(value, Ordering::Relaxed);
        }
        PIPE_MAX_SIZE => {
            if value == 0 || value > (1usize << 31) {
                return Err(super::EINVAL);
            }
            let pages = value.max(4096).div_ceil(4096);
            let rounded = pages
                .checked_next_power_of_two()
                .and_then(|p| p.checked_mul(4096))
                .filter(|&bytes| bytes <= (1usize << 31))
                .ok_or(super::EINVAL)?;
            PIPE_MAX_SIZE_VALUE.store(rounded, Ordering::Relaxed);
        }
        PIPE_USER_PAGES_SOFT => {
            if value > i32::MAX as usize {
                return Err(super::EINVAL);
            }
            PIPE_USER_PAGES_SOFT_VALUE.store(value, Ordering::Relaxed);
        }
        LEASE_BREAK_TIME => {
            if value > i32::MAX as usize {
                return Err(super::EINVAL);
            }
            LEASE_BREAK_TIME_VALUE.store(value, Ordering::Relaxed);
        }
        INOTIFY_MAX_QUEUED => {
            if value == 0 || value > i32::MAX as usize {
                return Err(super::EINVAL);
            }
            super::inotify::set_max_queued_events(value);
        }
        INOTIFY_MAX_INSTANCES => {
            if value == 0 || value > i32::MAX as usize {
                return Err(super::EINVAL);
            }
            super::inotify::set_max_user_instances(value);
        }
        INOTIFY_MAX_WATCHES => {
            if value == 0 || value > i32::MAX as usize {
                return Err(super::EINVAL);
            }
            super::inotify::set_max_user_watches(value);
        }
        _ => return Err(super::EROFS),
    }
    Ok((len, 0))
}

fn decimal_usize(mut value: usize, buf: &mut [u8; 10]) -> &[u8] {
    let mut start = buf.len();
    loop {
        start -= 1;
        buf[start] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            return &buf[start..];
        }
    }
}

fn copy_target(src: &[u8], output: &mut [u8]) -> Result<usize> {
    let dst = output.get_mut(..src.len()).ok_or(ENAMETOOLONG)?;
    dst.copy_from_slice(src);
    Ok(src.len())
}

// 删除标记只用于展示，不能拼回真实路径参与查找。根目录自带分隔符，
// 计算所需空间和实际输出必须使用相同的补斜杠条件。
pub(super) fn format_path_maybe_deleted(
    base: &[u8],
    name: Option<&[u8]>,
    deleted: bool,
    output: &mut [u8],
) -> Result<usize> {
    let slash = usize::from(name.is_some() && base != b"/");
    let name_len = name.map_or(0, <[u8]>::len);
    let suffix: &[u8] = if deleted { b" (deleted)" } else { b"" };
    let total = base.len() + slash + name_len + suffix.len();
    let dst = output.get_mut(..total).ok_or(ENAMETOOLONG)?;
    let mut pos = 0;
    dst[pos..pos + base.len()].copy_from_slice(base);
    pos += base.len();
    if slash != 0 {
        dst[pos] = b'/';
        pos += 1;
    }
    if let Some(name) = name {
        dst[pos..pos + name.len()].copy_from_slice(name);
        pos += name.len();
    }
    dst[pos..pos + suffix.len()].copy_from_slice(suffix);
    Ok(total)
}

impl FileState {
    pub(super) fn proc_mount_root(&self, inode: u32) -> super::PathRef {
        if inode == MOUNTS {
            return self.paths[self.fs_index].root;
        }
        let table = mountinfo_pid(inode)
            .or_else(|| mounts_pid(inode))
            .and_then(|pid| self.process_table_for_pid(pid));
        table.map_or(super::ROOT_PATH, |index| {
            self.paths[self.processes[index].fs].root
        })
    }

    pub(super) fn proc_ns_mnt_id(&self, inode: u32) -> Result<Option<u32>> {
        let Some(pid) = ns_mnt_pid(inode) else {
            return Ok(None);
        };
        let table = self.process_table_for_pid(pid).ok_or(ENOENT)?;
        Ok(Some(self.processes[table].mnt_ns.max(1)))
    }

    pub(super) fn format_mnt_ns_link(ns: u32, output: &mut [u8]) -> Result<usize> {
        let mut text = [0u8; 32];
        let mut out = StatBuffer {
            data: &mut text,
            len: 0,
        };
        write!(out, "mnt:[{}]", MNT_NS_INO_BASE + ns).unwrap();
        let len = out.len;
        copy_target(&text[..len], output)
    }

    pub(super) fn proc_directory_target(&self, inode: u32) -> Result<Option<super::PathRef>> {
        let (pid, is_root) = match (cwd_pid(inode), root_link_pid(inode)) {
            (Some(pid), _) => (pid, false),
            (_, Some(pid)) => (pid, true),
            _ => return Ok(None),
        };
        let table = self.process_table_for_pid(pid).ok_or(ENOENT)?;
        let process = &self.paths[self.processes[table].fs];
        Ok(Some(if is_root { process.root } else { process.cwd }))
    }

    #[inline(never)]
    pub(super) fn proc_directory_path<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        directory: super::PathRef,
        output: &mut [u8],
    ) -> Result<usize> {
        let mut path = [0; MAX_PATH];
        let root = self.paths[self.fs_index].root;
        let (start, _) = self.directory_path_from(fs, directory, root, &mut path, true)?;
        format_path_maybe_deleted(
            &path[start..path.len() - 1],
            None,
            directory.inode >= FIRST_INODE && self.ram.borrow().unlinked(directory.inode),
            output,
        )
    }

    pub(super) fn process_table_for_pid(&self, pid: u32) -> Option<usize> {
        if pid == 0 {
            return None;
        }
        self.processes.iter().position(|p| p.pid == pid as usize)
    }

    pub(super) fn has_live_pid(&self, pid: u32) -> bool {
        self.proc.has_pid(pid) || self.process_table_for_pid(pid).is_some()
    }

    // 槽号和代次共同标识枚举时的进程。先排除退出与槽位复用，再按当前
    // 首领文件表解析 fd，否则同号描述符可能已经属于下一批进程。
    pub(super) fn resolve_proc_fd_slot(
        &self,
        table: usize,
        generation: u8,
        fd: usize,
    ) -> Result<(super::Fd, super::OpenFile)> {
        if table >= MAX_FILE_TABLES
            || fd >= MAX_FDS
            || self.processes[table].pid == 0
            || self.slot_generations[table] != generation
        {
            return Err(ENOENT);
        }
        let entry = self
            .leader_table(table)
            .ok_or(ENOENT)?
            .entries
            .get(fd)
            .ok_or(ENOENT)?;
        let open = self.files[entry.slot()].expect("open description");
        Ok((entry, open))
    }

    pub(super) fn proc_lookup(&self, parent: u32, name: &[u8]) -> Result<u32> {
        if let Some((pid, entry)) = pid_entry(parent)
            && matches!(entry, FD_DIR | FDINFO_DIR)
        {
            let table = self.process_table_for_pid(pid).ok_or(ENOENT)?;
            if name == b".." {
                return Ok(dir_inode(pid));
            }
            let fd = parse_fd_name(name).ok_or(ENOENT)?;
            if self
                .leader_table(table)
                .ok_or(ENOENT)?
                .entries
                .get(fd)
                .is_none()
            {
                return Err(ENOENT);
            }
            let generation = self.slot_generations[table];
            return Ok(if entry == FD_DIR {
                fd_entry_inode(table, generation, fd)
            } else {
                fdinfo_entry_inode(table, generation, fd)
            });
        }
        self.proc
            .lookup(
                parent,
                name,
                self.vm_memory.is_some(),
                self.proc_pid(),
                |pid| self.process_table_for_pid(pid).is_some(),
            )
            .map(|inode| self.scoped_sysctl(inode))
    }

    pub(super) fn proc_metadata(&self, inode: u32) -> Result<Metadata> {
        if let Some((table, generation, fd)) = decode_fd_entry(inode) {
            let (_, open) = self.resolve_proc_fd_slot(table, generation, fd)?;
            let perm = if open.flags & O_PATH != 0 {
                0o700
            } else {
                match open.flags & 3 {
                    0 => 0o500,
                    1 => 0o300,
                    _ => 0o700,
                }
            };
            return Ok(Metadata {
                inode,
                mode: 0o120000 | perm,
                size: 64,
                uid: 0,
                gid: 0,
                rdev: 0,
                links: 1,
                blocks: 0,
                atime: (0, 0),
                mtime: (0, 0),
                ctime: (0, 0),
            });
        }
        if let Some((table, generation, fd)) = decode_fdinfo_entry(inode) {
            let _ = self.resolve_proc_fd_slot(table, generation, fd)?;
            return Ok(Metadata {
                inode,
                mode: 0o100400,
                size: 0,
                uid: 0,
                gid: 0,
                rdev: 0,
                links: 1,
                blocks: 0,
                atime: (0, 0),
                mtime: (0, 0),
                ctime: (0, 0),
            });
        }
        self.proc
            .metadata(inode, |pid| self.process_table_for_pid(pid).is_some())
    }

    pub(super) fn proc_read<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
        offset: u64,
        output: &mut [u8],
    ) -> Result<usize> {
        if let Some((table, generation, fd)) = decode_fdinfo_entry(inode) {
            let (entry, open) = self.resolve_proc_fd_slot(table, generation, fd)?;
            let ino = self
                .fd_metadata_for(fs, entry.slot(), open)
                .map_or(0, |meta| meta.inode);
            let flags = open.flags | if entry.cloexec() { O_CLOEXEC } else { 0 };
            let mount = open.mount;
            let mut text = [0u8; 512];
            let mut out = StatBuffer {
                data: &mut text,
                len: 0,
            };
            writeln!(
                out,
                "pos:\t{}\nflags:\t0{:o}\nmnt_id:\t{}\nino:\t{}",
                open.offset, flags, mount, ino
            )
            .unwrap();
            if let Object::EventFd(index) = open.object {
                writeln!(out, "eventfd-count:\t{:x}", self.eventfds.counter(index)).unwrap();
            } else if let Object::Epoll(index) = open.object {
                let epolls = self.epolls.borrow();
                for entry in epolls.entries(index) {
                    if out.len + 64 > out.data.len() {
                        break;
                    }
                    let _ = writeln!(
                        out,
                        "tfd: {:>8} events: {:>8x} data: {:>16x}",
                        entry.fd, entry.events, entry.data
                    );
                }
            } else if let Object::TimerFd(index) = open.object {
                let (clockid, ticks, rem_ns, int_ns) = self.timerfds.info(index);
                let _ = writeln!(
                    out,
                    "clockid: {}\nticks: {}\nsettime flags: 0x0\nit_value: ({}, {})\nit_interval: ({}, {})",
                    clockid,
                    ticks,
                    rem_ns / 1_000_000_000,
                    rem_ns % 1_000_000_000,
                    int_ns / 1_000_000_000,
                    int_ns % 1_000_000_000
                );
            } else if let Object::Inotify(index) = open.object {
                for watch in self.inotifies.watches(index) {
                    if out.len + 64 > out.data.len() {
                        break;
                    }
                    let _ = writeln!(
                        out,
                        "inotify wd:{} ino:{:x} sdev:{:x} mask:{:x}",
                        watch.wd,
                        watch.inode,
                        self.stat_device(watch.inode).encoded(),
                        watch.mask
                    );
                }
            }
            let len = out.len;
            let data = &text[..len];
            let rest = data.get(offset as usize..).unwrap_or_default();
            let count = rest.len().min(output.len());
            output[..count].copy_from_slice(&rest[..count]);
            return Ok(count);
        }
        if let Some((net, dev)) = net_tag(inode) {
            let mut text = [0u8; 16];
            let mut out = StatBuffer {
                data: &mut text,
                len: 0,
            };
            writeln!(out, "{}", self.networks[net].tags[dev]).unwrap();
            let len = out.len;
            let rest = text[..len].get(offset as usize..).unwrap_or_default();
            let count = rest.len().min(output.len());
            output[..count].copy_from_slice(&rest[..count]);
            return Ok(count);
        }
        if inode == CGROUPS {
            return self.cgroup_proc(None, offset, output);
        }
        if let Some((pid, PID_CGROUP)) = pid_entry(inode) {
            return self.cgroup_proc(Some(pid), offset, output);
        }
        self.proc.read(inode, offset, output, || self.memory())
    }

    pub(super) fn cgroup_target_uid(&self, pid: u32) -> Option<[u32; 2]> {
        let ids = self.proc.task(pid).ok()?.stat.credentials.uid;
        Some([ids.real, ids.saved])
    }

    pub(super) fn proc_entries(
        &self,
        dir: u32,
        mut next: u64,
        mut emit: impl FnMut(u32, u8, &[u8], u64) -> bool,
    ) -> u64 {
        if let Some((pid, entry)) = pid_entry(dir)
            && matches!(entry, FD_DIR | FDINFO_DIR)
        {
            let Some(table) = self.process_table_for_pid(pid) else {
                return next;
            };
            let parent = dir_inode(pid);
            if next == 0 {
                if !emit(dir, 4, b".", 1) {
                    return next;
                }
                next = 1;
            }
            if next == 1 {
                if !emit(parent, 4, b"..", 2) {
                    return next;
                }
                next = 2;
            }
            let generation = self.slot_generations[table];
            let kind = if entry == FD_DIR { 10 } else { 8 };
            let mut fd = next.saturating_sub(2) as usize;
            let Some(fds) = self.leader_table(table) else {
                return next;
            };
            while let Some((open_fd, _)) = fds.entries.next_open_from(fd) {
                let cookie = open_fd as u64 + 3;
                let child = if entry == FD_DIR {
                    fd_entry_inode(table, generation, open_fd)
                } else {
                    fdinfo_entry_inode(table, generation, open_fd)
                };
                let mut num = [0u8; 10];
                let name = decimal_usize(open_fd, &mut num);
                if !emit(child, kind, name, cookie) {
                    return next;
                }
                next = cookie;
                fd = open_fd + 1;
            }
            return next;
        }
        let mut table_pids = [0u32; MAX_FILE_TABLES];
        for (dst, proc) in table_pids.iter_mut().zip(self.processes.iter()) {
            if proc.pid != 0 && proc.pid < PROC_PID_MAX {
                *dst = proc.pid as u32;
            }
        }
        self.proc.entries(
            dir,
            next,
            self.vm_memory.is_some(),
            self.proc_pid(),
            &table_pids,
            |ino, kind, name, off| emit(self.scoped_sysctl(ino), kind, name, off),
        )
    }

    pub(super) fn proc_dir_name<'a>(
        &self,
        inode: u32,
        buf: &'a mut [u8; 10],
    ) -> Result<(&'a [u8], u32)> {
        self.proc
            .dir_name(inode, buf, |pid| self.process_table_for_pid(pid).is_some())
    }

    #[inline(never)]
    pub(super) fn proc_fd_link_target<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        table: usize,
        generation: u8,
        fd: usize,
        output: &mut [u8],
    ) -> Result<usize> {
        let (entry, open) = self.resolve_proc_fd_slot(table, generation, fd)?;
        let slot = entry.slot();
        match open.object {
            Object::PipeRead(q) | Object::PipeWrite(q) => {
                let mut text = [0u8; 32];
                let mut out = StatBuffer {
                    data: &mut text,
                    len: 0,
                };
                write!(out, "pipe:[{}]", super::PIPE_FIRST_INODE + q as u32).unwrap();
                {
                    let len = out.len;
                    copy_target(&text[..len], output)
                }
            }
            Object::Fifo(end) => {
                if let Ok(len) = self.proc_ram_path(fs, end.inode, output) {
                    return Ok(len);
                }
                let mut text = [0u8; 32];
                let mut out = StatBuffer {
                    data: &mut text,
                    len: 0,
                };
                write!(out, "pipe:[{}]", end.inode).unwrap();
                {
                    let len = out.len;
                    copy_target(&text[..len], output)
                }
            }
            Object::UnixStream(_) | Object::UnixSocket(_) => {
                let mut text = [0u8; 32];
                let mut out = StatBuffer {
                    data: &mut text,
                    len: 0,
                };
                write!(out, "socket:[{}]", super::unix::FIRST_INODE + slot as u32).unwrap();
                {
                    let len = out.len;
                    copy_target(&text[..len], output)
                }
            }
            Object::FsContext => copy_target(b"anon_inode:[fscontext]", output),
            Object::MountNs(ns) => Self::format_mnt_ns_link(ns, output),
            Object::EventFd(_) => copy_target(b"anon_inode:[eventfd]", output),
            Object::Epoll(_) => copy_target(b"anon_inode:[eventpoll]", output),
            Object::TimerFd(_) => copy_target(b"anon_inode:[timerfd]", output),
            Object::Inotify(_) => copy_target(b"anon_inode:inotify", output),
            Object::Fanotify(_) => copy_target(b"anon_inode:[fanotify]", output),
            #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
            Object::Socket(_) => {
                let mut text = [0u8; 32];
                let mut out = StatBuffer {
                    data: &mut text,
                    len: 0,
                };
                write!(out, "socket:[{}]", super::unix::FIRST_INODE + slot as u32).unwrap();
                {
                    let len = out.len;
                    copy_target(&text[..len], output)
                }
            }
            Object::Stdin | Object::Console => copy_target(b"/dev/console", output),
            Object::Node(inode) => self.proc_node_path(fs, inode, slot, output),
        }
    }

    #[inline(never)]
    pub(super) fn proc_ram_path<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
        output: &mut [u8],
    ) -> Result<usize> {
        let meta = self.ram.borrow().metadata(inode)?;
        let mut path = [0u8; MAX_PATH];
        if meta.is_directory() {
            let start = self.directory_path(fs, inode, &mut path, true)?;
            let base = &path[start..path.len() - 1];
            return format_path_maybe_deleted(base, None, meta.links == 0, output);
        }
        let ram = self.ram.borrow();
        let (name_slice, linked) = ram.entry_name(inode)?;
        let parent = ram.parent(inode)?;
        let mut name = [0u8; 255];
        let name_len = name_slice.len().min(name.len());
        name[..name_len].copy_from_slice(&name_slice[..name_len]);
        drop(ram);
        let start = self.directory_path(fs, parent, &mut path, true)?;
        let base = &path[start..path.len() - 1];
        format_path_maybe_deleted(base, Some(&name[..name_len]), !linked, output)
    }

    #[inline(never)]
    fn proc_node_path<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
        open_slot: usize,
        output: &mut [u8],
    ) -> Result<usize> {
        let mount = self.files[open_slot].ok_or(ENOENT)?.mount;
        let at = super::PathRef { inode, mount };
        let detached = self
            .instances
            .iter()
            .find(|m| m.id == mount && m.detached());
        if detached.is_some()
            || matches!(
                inode,
                CPU | CPU0 | CPU_ONLINE | CPU_POSSIBLE | CPU_PRESENT | CPU_OFFLINE
            )
            || self.instance_at_root(at).is_some()
            || (mount != self.mount_id(inode)
                && (inode >= FIRST_INODE
                    || super::overlay::contains(inode)
                    || fat::contains(inode)
                    || super::ext2::contains(inode)))
        {
            let mut path = [0; MAX_PATH];
            let (start, visible) = self.directory_path_from(
                fs,
                at,
                detached.map_or(self.paths[self.fs_index].root, |m| super::PathRef {
                    inode: m.root,
                    mount,
                }),
                &mut path,
                true,
            )?;
            if !visible {
                return Err(ENOENT);
            }
            let deleted = if super::overlay::contains(inode) {
                self.overlay_unlinked(inode)
            } else if super::ext2::contains(inode) {
                self.ext2_media()
                    .is_ok_and(|mut disk| self.ext2_mount.borrow().is_unlinked(&mut disk, inode))
            } else {
                inode >= FIRST_INODE && self.ram.borrow().unlinked(inode)
            };
            return format_path_maybe_deleted(&path[start..MAX_PATH - 1], None, deleted, output);
        }
        if inode >= FIRST_INODE {
            return self.proc_ram_path(fs, inode, output);
        }
        if super::overlay::contains(inode) {
            let (parent, name, unlinked) = self.overlay_node_name(inode)?;
            let mut path = [0u8; MAX_PATH];
            if parent == 0 {
                if unlinked {
                    let root = self.overlay_filesystem_id(inode);
                    let start = self.directory_path(fs, root, &mut path, true)?;
                    let base = &path[start..path.len() - 1];
                    return format_path_maybe_deleted(base, Some(&name), true, output);
                }
                let start = self.directory_path(fs, inode, &mut path, true)?;
                let base = &path[start..path.len() - 1];
                return format_path_maybe_deleted(base, None, false, output);
            }
            let start = self.directory_path(fs, parent, &mut path, true)?;
            let base = &path[start..path.len() - 1];
            return format_path_maybe_deleted(base, Some(&name), unlinked, output);
        }
        if let Ok(meta) = self.metadata(fs, inode)
            && meta.is_directory()
        {
            let mut path = [0u8; MAX_PATH];
            let start = self.directory_path(fs, inode, &mut path, true)?;
            let base = &path[start..path.len() - 1];
            return copy_target(base, output);
        }
        if let Some(name) = self
            .blocks
            .path(inode)
            .or_else(|| super::loopdev::path(inode))
            .or_else(|| super::ramdisk::path(inode))
        {
            return copy_target(name, output);
        }
        if rtc::device_number(inode).is_some() {
            let name = match inode {
                rtc::RTC0 => b"/dev/rtc0".as_slice(),
                rtc::NULL => b"/dev/null".as_slice(),
                rtc::ZERO => b"/dev/zero".as_slice(),
                rtc::URANDOM => b"/dev/urandom".as_slice(),
                _ => b"/dev/unknown".as_slice(),
            };
            return copy_target(name, output);
        }
        if let Some(slot) = inode
            .checked_sub(runtime::FIRST_INODE)
            .map(|i| i as usize)
            .filter(|&i| i < runtime::SLOTS)
            && let Some(rt) = self.runtimes[slot]
        {
            let mut path = [0u8; MAX_PATH];
            let start = self.directory_path(fs, rt.parent, &mut path, true)?;
            let base = &path[start..path.len() - 1];
            return format_path_maybe_deleted(base, Some(runtime::NAMES[slot]), false, output);
        }
        if is_proc(inode) {
            return self.format_proc_path(inode, output);
        }
        if fat::contains(inode) {
            let mut fat_name = [0u8; 255];
            let (name_len, parent) = {
                let mount = self.mount.borrow();
                let len = mount.name(inode, &mut fat_name)?;
                let parent = mount.parent(inode)?;
                (len, parent)
            };
            let mut path = [0u8; MAX_PATH];
            let start = self.directory_path(fs, parent, &mut path, true)?;
            let base = &path[start..path.len() - 1];
            return format_path_maybe_deleted(base, Some(&fat_name[..name_len]), false, output);
        }
        if super::ext2::contains(inode) {
            let deleted = self
                .ext2_media()
                .is_ok_and(|mut disk| self.ext2_mount.borrow().is_unlinked(&mut disk, inode));
            let open_name = &self.open_names[open_slot];
            if open_name.len != 0 {
                let mut path = [0u8; MAX_PATH];
                if let Ok(start) = self.directory_path(fs, open_name.parent, &mut path, true) {
                    let base = &path[start..path.len() - 1];
                    return format_path_maybe_deleted(
                        base,
                        Some(&open_name.name[..usize::from(open_name.len)]),
                        deleted,
                        output,
                    );
                }
            }
        }
        if let Ok(size) = self.proc_open_name_path(fs, &self.open_names[open_slot], output) {
            return Ok(size);
        }
        let mut text = [0u8; 32];
        let mut out = StatBuffer {
            data: &mut text,
            len: 0,
        };
        write!(out, "/inode:{inode}").unwrap();
        {
            let len = out.len;
            copy_target(&text[..len], output)
        }
    }

    #[inline(never)]
    pub(super) fn proc_open_name_path<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        name: &super::OpenName,
        output: &mut [u8],
    ) -> Result<usize> {
        if name.len == 0 {
            return Err(ENOENT);
        }
        let mut path = [0; MAX_PATH];
        let start = self.directory_path(fs, name.parent, &mut path, true)?;
        format_path_maybe_deleted(
            &path[start..path.len() - 1],
            Some(&name.name[..usize::from(name.len)]),
            false,
            output,
        )
    }

    fn format_proc_path(&self, inode: u32, output: &mut [u8]) -> Result<usize> {
        let mut text = [0u8; 64];
        let mut out = StatBuffer {
            data: &mut text,
            len: 0,
        };
        match inode {
            ROOT => out.append(b"/proc"),
            MOUNTS => out.append(b"/proc/mounts"),
            MEMINFO => out.append(b"/proc/meminfo"),
            CPUINFO => out.append(b"/proc/cpuinfo"),
            VERSION => out.append(b"/proc/version"),
            FILESYSTEMS => out.append(b"/proc/filesystems"),
            CGROUPS => out.append(b"/proc/cgroups"),
            DEVICES => out.append(b"/sys/devices"),
            SYSTEM => out.append(b"/sys/devices/system"),
            CPU => out.append(b"/sys/devices/system/cpu"),
            NODE => out.append(b"/sys/devices/system/node"),
            CPU0 => out.append(b"/sys/devices/system/cpu/cpu0"),
            CPU_ONLINE => out.append(b"/sys/devices/system/cpu/online"),
            CPU_POSSIBLE => out.append(b"/sys/devices/system/cpu/possible"),
            CPU_PRESENT => out.append(b"/sys/devices/system/cpu/present"),
            CPU_OFFLINE => out.append(b"/sys/devices/system/cpu/offline"),
            NODE_MEMORY => out.append(b"/sys/devices/system/node/has_normal_memory"),
            BOOT => out.append(b"/boot"),
            BOOT_CONFIG => {
                out.append(b"/boot/");
                out.append(BOOT_CONFIG_NAME);
            }
            SYSFS_ROOT => out.append(b"/sys"),
            SYSFS_BLOCK => out.append(b"/sys/block"),
            LIB_DIR => out.append(b"/lib"),
            LIB_MODULES => out.append(b"/lib/modules"),
            LIB_MODULES_REL => {
                out.append(b"/lib/modules/");
                out.append(RELEASE_NAME);
            }
            LIB_MODULES_BUILTIN => {
                out.append(b"/lib/modules/");
                out.append(RELEASE_NAME);
                out.append(b"/modules.builtin");
            }
            LIB_MODULES_DEP => {
                out.append(b"/lib/modules/");
                out.append(RELEASE_NAME);
                out.append(b"/modules.dep");
            }
            _ if sysfs_loop_dir_index(inode).is_some() => {
                let idx = sysfs_loop_dir_index(inode).unwrap();
                let _ = write!(out, "/sys/block/loop{idx}");
            }
            _ if sysfs_loop_stat_index(inode).is_some() => {
                let idx = sysfs_loop_stat_index(inode).unwrap();
                let _ = write!(out, "/sys/block/loop{idx}/stat");
            }
            SYS => out.append(b"/proc/sys"),
            NET => out.append(b"/proc/sys/net"),
            IPV4 => out.append(b"/proc/sys/net/ipv4"),
            CONF => out.append(b"/proc/sys/net/ipv4/conf"),
            ALL => out.append(b"/proc/sys/net/ipv4/conf/all"),
            DEFAULT => out.append(b"/proc/sys/net/ipv4/conf/default"),
            LO => out.append(b"/proc/sys/net/ipv4/conf/lo"),
            FIRST_TAG..=LAST_TAG => {
                let name = ["all", "default", "lo"][(inode - FIRST_TAG) as usize % 3];
                write!(out, "/proc/sys/net/ipv4/conf/{name}/tag").unwrap()
            }
            VM => out.append(b"/proc/sys/vm"),
            DROP_CACHES => out.append(b"/proc/sys/vm/drop_caches"),
            KERNEL => out.append(b"/proc/sys/kernel"),
            PID_MAX => out.append(b"/proc/sys/kernel/pid_max"),
            TAINTED => out.append(b"/proc/sys/kernel/tainted"),
            FS => out.append(b"/proc/sys/fs"),
            PIPE_MAX_SIZE => out.append(b"/proc/sys/fs/pipe-max-size"),
            PIPE_USER_PAGES_SOFT => out.append(b"/proc/sys/fs/pipe-user-pages-soft"),
            LEASE_BREAK_TIME => out.append(b"/proc/sys/fs/lease-break-time"),
            INOTIFY_DIR => out.append(b"/proc/sys/fs/inotify"),
            INOTIFY_MAX_QUEUED => out.append(b"/proc/sys/fs/inotify/max_queued_events"),
            INOTIFY_MAX_INSTANCES => out.append(b"/proc/sys/fs/inotify/max_user_instances"),
            INOTIFY_MAX_WATCHES => out.append(b"/proc/sys/fs/inotify/max_user_watches"),
            SELF => out.append(b"/proc/self"),
            _ => {
                if let Some((pid, entry)) = pid_entry(inode) {
                    let suffix = match entry {
                        0 => "",
                        STAT => "/stat",
                        CMDLINE => "/cmdline",
                        EXE => "/exe",
                        STATUS => "/status",
                        PID_MOUNTS => "/mounts",
                        CWD => "/cwd",
                        ROOT_LINK => "/root",
                        FD_DIR => "/fd",
                        FDINFO_DIR => "/fdinfo",
                        MAPS => "/maps",
                        MOUNTINFO => "/mountinfo",
                        PID_CGROUP => "/cgroup",
                        NS_DIR => "/ns",
                        NS_MNT => "/ns/mnt",
                        _ => "",
                    };
                    write!(out, "/proc/{pid}{suffix}").unwrap();
                } else if let Some((table, _, fd)) = decode_fd_entry(inode) {
                    let pid = self.processes[table].pid;
                    write!(out, "/proc/{pid}/fd/{fd}").unwrap();
                } else if let Some((table, _, fd)) = decode_fdinfo_entry(inode) {
                    let pid = self.processes[table].pid;
                    write!(out, "/proc/{pid}/fdinfo/{fd}").unwrap();
                } else {
                    out.append(b"/proc");
                }
            }
        }
        {
            let len = out.len;
            copy_target(&text[..len], output)
        }
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) fn proc_supervisor(&mut self, pid: usize, start_ticks: u64) {
        self.proc.supervisor.stat = ProcStat {
            pid: pid as u32,
            pgid: pid as i32,
            sid: pid as i32,
            state: b'S', // Waiting on the boot stack during user execution.
            threads: 1,
            start_ticks,
            comm: ProcStat::command("suite-init"),
            ..ProcStat::EMPTY
        };
    }

    /// The supervisor has no userspace slot. RV publishes other tasks by value.
    pub(crate) fn proc_priority(&mut self, slot: Option<usize>, nice: i8, rt_priority: u8) {
        let stat = match slot {
            Some(index) => &mut self.proc.tasks[index].stat,
            None => &mut self.proc.supervisor.stat,
        };
        stat.nice = nice;
        stat.rt_priority = rt_priority;
    }

    // 读取 maps 涉及另一进程的地址布局。PID 能被枚举只说明目标存在，
    // 是否允许观察映射还要按当前进程与目标的关系和凭据分别判断。
    /// Consult the published target snapshot, not the thread reading procfs.
    #[allow(dead_code)] // Consumer on C's /proc/<pid>/maps branch.
    pub(crate) fn can_read_maps(&self, pid: u32) -> Result<bool> {
        let target = &self.proc.task(pid)?.stat;
        let same_group = self.processes[self.active].pid == pid as usize;
        Ok(self
            .credentials
            .can_read_maps(&target.credentials, same_group, target.dumpable))
    }

    #[cfg(target_arch = "riscv64")]
    pub(crate) fn publish_proc_stats(&mut self, stats: impl Iterator<Item = ProcStat>) {
        let mut slots = self.proc.tasks.iter_mut();
        for stat in stats {
            // The RV process limit is smaller than the number of procfs slots.
            slots.next().expect("RV process table fits procfs").stat = stat;
        }
        for unused in slots {
            unused.stat.pid = 0;
        }
    }

    pub(crate) fn set_exec_identity(
        &mut self,
        identity: ExecIdentity,
        interpreter: Option<ExecIdentity>,
    ) {
        let slot = self.active;
        self.fanotify_exec(&identity);
        if let Some(loader) = &interpreter {
            self.fanotify_exec(loader);
        }
        let old = self.proc.drop_executable(slot);
        self.proc.image_end = self.proc.image_end.max(slot + 1);
        self.proc.images[slot].exe = Some(identity);
        self.proc.images[slot].interpreter = interpreter;
        self.proc.bind_executable(slot, self.processes[slot].pid);
        for old in old {
            self.collect_dentry(old.entry, old.inode);
            self.release_detached(old.mount);
        }
    }
}

#[cfg(any(target_arch = "loongarch64", test))]
impl FileState {
    // Only the executable runner knows when the old image has been replaced.
    pub(crate) fn proc_exec<'a>(
        &mut self,
        slot: usize,
        path: &str,
        argv: impl IntoIterator<Item = &'a [u8]>,
    ) {
        let task = &mut self.proc.tasks[slot];
        task.stat.comm = ProcStat::command(path);
        task.argv_len = 0;
        for arg in argv {
            // The complete initial stack (including all strings) fit in 32 KiB
            // before launch, and execve's checked input limit is smaller.
            let end = task.argv_len + arg.len();
            task.argv[task.argv_len..end].copy_from_slice(arg);
            task.argv[end] = 0;
            task.argv_len = end + 1;
        }
        if task.argv_len == 0 {
            // initial_exec_stack supplies an empty argv[0] for an empty vector.
            task.argv[0] = 0;
            task.argv_len = 1;
        }
    }

    pub(crate) fn proc_fork(&mut self, parent: usize, child: usize) {
        let [src, dest] = self
            .proc
            .tasks
            .get_disjoint_mut([parent, child])
            .expect("distinct task slots");
        dest.stat.comm = src.stat.comm;
        dest.argv_len = src.argv_len;
        dest.argv[..src.argv_len].copy_from_slice(&src.argv[..src.argv_len]);
    }

    pub(crate) fn proc_credentials(
        &mut self,
        slot: usize,
        credentials: super::Credentials,
        dumpable: bool,
    ) {
        let stat = &mut self.proc.tasks[slot].stat;
        stat.credentials = credentials;
        stat.dumpable = dumpable;
    }

    pub(crate) fn proc_task(
        &mut self,
        slot: usize,
        (pid, ppid): (usize, usize),
        (pgid, sid): (i32, i32),
        (state, threads): (u8, usize),
        user_ticks: u64,
        start_ticks: u64,
    ) {
        debug_assert!(pid < PROC_PID_MAX && ppid < PROC_PID_MAX);
        let task = &mut self.proc.tasks[slot].stat;
        task.threads = threads;
        task.pid = pid as u32;
        task.ppid = ppid as u32;
        task.pgid = pgid;
        task.sid = sid;
        task.state = state;
        task.cpu_ticks[0] = user_ticks;
        task.start_ticks = start_ticks;
    }
}

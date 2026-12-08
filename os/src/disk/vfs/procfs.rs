// SPDX-License-Identifier: GPL-3.0-only
//! Kernel views for mounts, managed memory, live tasks and sysctls.
use super::{ENOENT, FIRST_INODE, MAX_FILE_TABLES, Metadata, PROC_PID_MAX, Result, ext4};
use super::{ExecIdentity, FileState};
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
// Boot-global sticky flags. Resetting the test workspace does not clear them.
static TAINT: AtomicUsize = AtomicUsize::new(0);
// Reserve one directory and five entries for each valid PID. The range
// depends on the PID limit, independently of the open file-table capacity.
const STRIDE: u32 = 6;
pub(super) const FIRST: u32 = CPUINFO - STRIDE * (PROC_PID_MAX as u32 - 1);
const STAT: u32 = 1;
const CMDLINE: u32 = 2;
const EXE: u32 = 3;
const STATUS: u32 = 4;
const PID_MOUNTS: u32 = 5;

pub(super) fn is_proc(inode: u32) -> bool {
    (FIRST..=MOUNTS).contains(&inode)
}

fn dir_inode(pid: u32) -> u32 {
    FIRST + STRIDE * (pid - 1)
}

pub(super) fn is_mounts(inode: u32) -> bool {
    inode == MOUNTS || (FIRST..CPUINFO).contains(&inode) && (inode - FIRST) % STRIDE == PID_MOUNTS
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
    pub cpu_ticks: [u64; 4], // utime, stime, cutime and cstime, in USER_HZ
    pub threads: usize,
    pub start_ticks: u64,
    pub comm: [u8; 15],
}

impl ProcStat {
    const EMPTY: Self = Self {
        pid: 0,
        ppid: 0,
        pgid: 0,
        sid: 0,
        state: 0,
        cpu_ticks: [0; 4],
        threads: 0,
        start_ticks: 0,
        comm: [0; 15],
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
        write!(
            out,
            ") {} {} {} {} 0 -1 0 0 0 0 0 {} {} {} {} 20 0 {} 0 {}",
            self.state as char,
            self.ppid,
            self.pgid,
            self.sid,
            self.cpu_ticks[0],
            self.cpu_ticks[1],
            self.cpu_ticks[2],
            self.cpu_ticks[3],
            self.threads,
            self.start_ticks
        )
        .unwrap();
        for field in 23..=52 {
            out.append(if field == 38 { b" 17" } else { b" 0" });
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
            "\nState:\t{state}\nTgid:\t{}\nPid:\t{}\nPPid:\t{}\nThreads:\t{}\n",
            self.pid, self.pid, self.ppid, self.threads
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
}
impl RunningImage {
    const EMPTY: Self = Self { pid: 0, exe: None };
}
pub(super) struct Processes {
    supervisor: Process,
    tasks: [Process; SLOTS],
    images: [RunningImage; MAX_FILE_TABLES],
}

impl Processes {
    pub(super) const EMPTY: Self = Self {
        supervisor: Process::EMPTY,
        tasks: [const { Process::EMPTY }; SLOTS],
        images: [RunningImage::EMPTY; MAX_FILE_TABLES],
    };

    pub(super) fn reset(&mut self) {
        self.images.fill(RunningImage::EMPTY);
        for task in &mut self.tasks {
            task.stat = ProcStat::EMPTY;
            task.argv_len = 0;
        }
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
                || self.images.iter().any(|p| p.pid == pid))
    }

    pub(super) fn lookup(
        &self,
        parent: u32,
        name: &[u8],
        has_memory: bool,
        current_pid: u32,
    ) -> Result<u32> {
        if parent == ROOT {
            return match name {
                b".." => Ok(ext4::ROOT),
                b"mounts" => Ok(MOUNTS),
                b"cpuinfo" => Ok(CPUINFO),
                b"sys" => Ok(SYS),
                b"self" if self.has_pid(current_pid) => Ok(SELF),
                b"meminfo" if has_memory => Ok(MEMINFO),
                [b'1'..=b'9', ..] => {
                    let pid = core::str::from_utf8(name)
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .ok_or(ENOENT)?;
                    self.has_pid(pid).then(|| dir_inode(pid)).ok_or(ENOENT)
                }
                _ => Err(ENOENT),
            };
        }
        if parent == SYS {
            return match name {
                b".." => Ok(ROOT),
                b"kernel" => Ok(KERNEL),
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
        // lookup's caller already resolved the parent to a live directory.
        match name {
            b".." => Ok(ROOT),
            b"exe" if self.executable(parent + EXE).is_some() => Ok(parent + EXE),
            b"mounts" => Ok(parent + PID_MOUNTS),
            b"stat" | b"status" | b"cmdline"
                if let Ok(task) = self.task((parent - FIRST) / STRIDE + 1)
                    && task.stat.state != 0
                    && (name != b"cmdline" || self.has_cmdline(task)) =>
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
    ) -> Result<(&'a [u8], u32)> {
        match inode {
            ROOT => return Ok((b"proc", ext4::ROOT)),
            SYS => return Ok((b"sys", ROOT)),
            KERNEL => return Ok((b"kernel", SYS)),
            _ => {}
        }
        let pid = (inode - FIRST) / STRIDE + 1;
        self.has_pid(pid).then_some(()).ok_or(ENOENT)?;
        Ok((decimal(pid, buf), ROOT))
    }

    pub(super) fn executable(&self, inode: u32) -> Option<ExecIdentity> {
        let index = inode.checked_sub(FIRST)?;
        if inode >= CPUINFO || index % STRIDE != EXE {
            return None;
        }
        let pid = index / STRIDE + 1;
        self.images.iter().find(|image| image.pid == pid)?.exe
    }

    pub(super) fn self_target(
        &self,
        inode: u32,
        current_pid: u32,
        output: &mut [u8],
    ) -> Option<Result<usize>> {
        if inode != SELF {
            return None;
        }
        let mut number = [0; 10];
        if !self.has_pid(current_pid) {
            return Some(Err(ENOENT));
        }
        let value = decimal(current_pid, &mut number);
        Some(
            output
                .get_mut(..value.len())
                .ok_or(super::ENAMETOOLONG)
                .map(|dst| {
                    dst.copy_from_slice(value);
                    value.len()
                }),
        )
    }

    pub(super) fn keeps_image(&self, check: impl Fn(u32) -> bool) -> bool {
        self.images
            .iter()
            .filter_map(|task| task.exe)
            .any(|exe| check(exe.inode))
    }

    pub(super) fn keeps_dentry(&self, entry: super::ram::Entry) -> bool {
        self.images
            .iter()
            .filter_map(|task| task.exe)
            .any(|exe| exe.entry == Some(entry))
    }

    pub(super) fn inherit_executable(&mut self, parent: usize, child: usize, pid: usize) {
        if let Some(exe) = self.images[parent].exe {
            self.images[child].exe = Some(exe);
            self.bind_executable(child, pid);
        }
    }

    pub(super) fn bind_executable(&mut self, slot: usize, pid: usize) {
        if self.images[slot].exe.is_some() && (1..PROC_PID_MAX).contains(&pid) {
            self.images[slot].pid = pid as u32;
        }
    }

    pub(super) fn drop_executable(&mut self, slot: usize) -> Option<ExecIdentity> {
        let exe = self.images[slot].exe.take()?;
        self.images[slot].pid = 0;
        Some(exe)
    }

    pub(super) fn metadata(&self, inode: u32) -> Result<Metadata> {
        let (mode, links, size) = match inode {
            ROOT | SYS => (0o40555, 3, 0),
            KERNEL => (0o40555, 2, 0),
            MOUNTS | MEMINFO | PID_MAX | CPUINFO => (0o100444, 1, 0),
            TAINTED => (0o100644, 1, 0),
            SELF => (0o120777, 1, 0),
            _ if self.executable(inode).is_some() => (0o120777, 1, 0),
            _ => {
                let pid = (inode - FIRST) / STRIDE + 1;
                let entry = (inode - FIRST) % STRIDE;
                if entry == 0 && self.has_pid(pid) {
                    (0o40555, 2, 0)
                } else if (entry == PID_MOUNTS && self.has_pid(pid))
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

    pub(super) fn read(
        &self,
        inode: u32,
        offset: u64,
        output: &mut [u8],
        memory: impl FnOnce() -> super::memory::MemoryPages,
    ) -> Result<usize> {
        let mut text = [0; 512]; // Bounded proc records, including one online CPU.
        let data = if matches!(inode, MEMINFO | CPUINFO | PID_MAX | TAINTED) {
            let mut out = StatBuffer {
                data: &mut text,
                len: 0,
            };
            match inode {
                MEMINFO => memory().write_meminfo(&mut out),
                CPUINFO => write_cpuinfo(&mut out),
                PID_MAX => writeln!(out, "{PROC_PID_MAX}"),
                _ => writeln!(out, "{}", TAINT.load(Ordering::Relaxed)),
            }
            .unwrap();
            let len = out.len;
            &text[..len]
        } else if matches!(inode, ROOT | SYS | KERNEL) {
            return Err(super::EISDIR);
        } else {
            let task = self.task((inode - FIRST) / STRIDE + 1)?;
            match (inode - FIRST) % STRIDE {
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
                _ => return Err(super::EISDIR),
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
        mut emit: impl FnMut(u32, u8, &[u8], u64) -> bool,
    ) -> u64 {
        let task = if dir == ROOT {
            None
        } else {
            self.task((dir - FIRST) / STRIDE + 1).ok()
        };
        let entries: &[(u32, u8, &[u8], bool)] = if dir == ROOT {
            &[
                (ROOT, 4, b".", true),
                (ext4::ROOT, 4, b"..", true),
                (MOUNTS, 8, b"mounts", true),
                (SYS, 4, b"sys", true),
                (MEMINFO, 8, b"meminfo", has_memory),
                (SELF, 10, b"self", self.has_pid(current_pid)),
                (CPUINFO, 8, b"cpuinfo", true),
            ]
        } else if dir == SYS {
            &[
                (SYS, 4, b".", true),
                (ROOT, 4, b"..", true),
                (KERNEL, 4, b"kernel", true),
            ]
        } else if dir == KERNEL {
            &[
                (KERNEL, 4, b".", true),
                (SYS, 4, b"..", true),
                (PID_MAX, 8, b"pid_max", true),
                (TAINTED, 8, b"tainted", true),
            ]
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
                .chain(self.images.iter().map(|p| p.pid))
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
pub(super) fn write_tainted<U: super::User>(ptr: usize, len: usize, offset: u64) -> Result<usize> {
    // A numeric sysctl consumes a whole value at the start of the file.
    let mut buf = [0; 64];
    if offset != 0 || len > buf.len() {
        return Err(super::EINVAL);
    }
    U::load(ptr, &mut buf[..len])?;
    let value = core::str::from_utf8(&buf[..len])
        .ok()
        .and_then(|text| text.trim_ascii().parse::<usize>().ok())
        .ok_or(super::EINVAL)?;
    TAINT.fetch_or(value, Ordering::Relaxed);
    Ok(len)
}

impl FileState {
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

    pub(crate) fn set_exec_identity(&mut self, identity: ExecIdentity) {
        let slot = self.active;
        let old = self.proc.images[slot].exe.replace(identity);
        self.proc.bind_executable(slot, self.processes[slot].pid);
        if let Some(old) = old {
            self.collect_dentry(old.entry, old.inode);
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

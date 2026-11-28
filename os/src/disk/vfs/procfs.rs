// SPDX-License-Identifier: GPL-3.0-only
//! Read-only kernel views for mounts, managed memory and live tasks.
#[cfg(any(target_arch = "loongarch64", test))]
use super::FileState;
use super::{ENOENT, FIRST_INODE, MAX_FILE_TABLES, Metadata, PROC_PID_MAX, Result, ext4};
use core::fmt::{self, Write};

pub(super) const ROOT: u32 = FIRST_INODE - 2;
const MOUNTS: u32 = FIRST_INODE - 1;
const MEMINFO: u32 = ROOT - 1;
// One inode per directory/stat/cmdline. PIDs increase without reuse during a
// suite boot, so an old fd cannot start referring to a later occupant of a slot.
const STRIDE: u32 = 3;
pub(super) const FIRST: u32 = if SLOTS == 0 {
    MEMINFO // The fixed proc entries also exist without per-process directories.
} else {
    MEMINFO - STRIDE * PROC_PID_MAX as u32
};
const STAT: u32 = 1;
const CMDLINE: u32 = 2;
const MOUNT_TABLE: &[u8] = b"/dev/root / ext4 ro 0 0\nproc /proc proc ro 0 0\n";

pub(super) fn is_proc(inode: u32) -> bool {
    (FIRST..=MOUNTS).contains(&inode)
}

fn dir_inode(pid: u32) -> u32 {
    FIRST + STRIDE * (pid - 1)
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

// No task provider on RV yet. Avoid reserving command storage in that kernel.
const SLOTS: usize = if cfg!(any(target_arch = "loongarch64", test)) {
    MAX_FILE_TABLES
} else {
    0
};
const CMD_BYTES: usize = 32 * 1024; // LA suite initial stack; execve input is smaller.

struct Process {
    pid: u32,
    ppid: u32,
    state: u8,
    user_ticks: u64,
    start_ticks: u64,
    comm: [u8; 15],
    comm_len: usize,
    argv: [u8; CMD_BYTES],
    argv_len: usize,
}

impl Process {
    const EMPTY: Self = Self {
        pid: 0,
        ppid: 0,
        state: 0,
        user_ticks: 0,
        start_ticks: 0,
        comm: [0; 15],
        comm_len: 0,
        argv: [0; CMD_BYTES],
        argv_len: 0,
    };

    fn stat(&self, data: &mut [u8]) -> usize {
        // Write the basename as bytes: the Linux comm limit may split a UTF-8
        // code point. Fields 14 and 22 are in USER_HZ; counters unavailable
        // in this single-threaded runner are zero.
        let mut out = StatBuffer { data, len: 0 };
        write!(out, "{} (", self.pid).unwrap();
        out.append(&self.comm[..self.comm_len]);
        write!(
            out,
            ") {} {} 1 1 0 -1 0 0 0 0 0 {} 0 0 0 20 0 1 0 {}",
            self.state as char, self.ppid, self.user_ticks, self.start_ticks
        )
        .unwrap();
        for field in 23..=52 {
            out.append(if field == 38 { b" 17" } else { b" 0" });
        }
        out.append(b"\n");
        out.len
    }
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

pub(super) struct Processes([Process; SLOTS]);

impl Processes {
    pub(super) const EMPTY: Self = Self([const { Process::EMPTY }; SLOTS]);

    pub(super) fn reset(&mut self) {
        for task in &mut self.0 {
            task.pid = 0;
            task.argv_len = 0;
            task.comm_len = 0;
        }
    }

    fn task(&self, pid: u32) -> Result<&Process> {
        self.0
            .iter()
            .find(|p| p.pid == pid && pid != 0)
            .ok_or(ENOENT)
    }

    pub(super) fn lookup(&self, parent: u32, name: &[u8], has_memory: bool) -> Result<u32> {
        if parent == ROOT {
            return match name {
                b".." => Ok(ext4::ROOT),
                b"mounts" => Ok(MOUNTS),
                b"meminfo" if has_memory => Ok(MEMINFO),
                [b'1'..=b'9', ..] => {
                    let pid = core::str::from_utf8(name)
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .ok_or(ENOENT)?;
                    self.task(pid).map(|_| dir_inode(pid))
                }
                _ => Err(ENOENT),
            };
        }
        // lookup's caller already resolved the parent to a live directory.
        match name {
            b".." => Ok(ROOT),
            b"stat" => Ok(parent + STAT),
            b"cmdline" => Ok(parent + CMDLINE),
            _ => Err(ENOENT),
        }
    }

    pub(super) fn dir_name<'a>(
        &self,
        inode: u32,
        buf: &'a mut [u8; 10],
    ) -> Result<(&'a [u8], u32)> {
        if inode == ROOT {
            return Ok((b"proc", ext4::ROOT));
        }
        let pid = (inode - FIRST) / STRIDE + 1;
        self.task(pid)?;
        Ok((decimal(pid, buf), ROOT))
    }

    pub(super) fn metadata(&self, inode: u32) -> Result<Metadata> {
        let (mode, links, size) = match inode {
            ROOT => (0o40555, 2, 0),
            MOUNTS => (0o100444, 1, MOUNT_TABLE.len() as u64),
            MEMINFO => (0o100444, 1, 0),
            _ => {
                self.task((inode - FIRST) / STRIDE + 1)?;
                if (inode - FIRST).is_multiple_of(STRIDE) {
                    (0o40555, 2, 0)
                } else {
                    (0o100444, 1, 0) // Linux proc process files report st_size 0.
                }
            }
        };
        Ok(Metadata {
            inode,
            mode,
            size,
            uid: 0,
            gid: 0,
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
        let mut text = [0; 512]; // Bounded proc records: meminfo or one 52-field pid/stat.
        let data = if inode == MOUNTS {
            MOUNT_TABLE
        } else if inode == MEMINFO {
            let mut out = StatBuffer {
                data: &mut text,
                len: 0,
            };
            memory().write_meminfo(&mut out).unwrap();
            let len = out.len;
            &text[..len]
        } else {
            let task = self.task((inode - FIRST) / STRIDE + 1)?;
            match (inode - FIRST) % STRIDE {
                STAT => {
                    let len = task.stat(&mut text);
                    &text[..len]
                }
                CMDLINE if task.state == b'Z' => &[][..],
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
        mut emit: impl FnMut(u32, u8, &[u8], u64) -> bool,
    ) -> u64 {
        let entries: &[(u32, u8, &[u8])] = if dir == ROOT {
            const ROOT_ENTRIES: &[(u32, u8, &[u8])] = &[
                (ROOT, 4, b"."),
                (ext4::ROOT, 4, b".."),
                (MOUNTS, 8, b"mounts"),
                (MEMINFO, 8, b"meminfo"),
            ];
            if has_memory {
                ROOT_ENTRIES
            } else {
                &ROOT_ENTRIES[..3]
            }
        } else {
            &[
                (dir, 4, b"."),
                (ROOT, 4, b".."),
                (dir + STAT, 8, b"stat"),
                (dir + CMDLINE, 8, b"cmdline"),
            ]
        };
        for (i, &(inode, kind, name)) in entries.iter().enumerate().skip(next as usize) {
            let cookie = i as u64 + 1;
            if !emit(inode, kind, name, cookie) {
                return next;
            }
            next = cookie;
        }
        if dir == ROOT {
            // Cookies follow PIDs, not recyclable task slots. A short getdents
            // can resume even if a process exits between the two reads.
            let base = entries.len() as u64;
            while let Some(pid) = self
                .0
                .iter()
                .map(|p| p.pid)
                .filter(|&pid| base + u64::from(pid) > next)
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

#[cfg(any(target_arch = "loongarch64", test))]
impl FileState {
    // Only the executable runner knows when the old image has been replaced.
    pub(crate) fn proc_exec<'a>(
        &mut self,
        slot: usize,
        path: &str,
        argv: impl IntoIterator<Item = &'a [u8]>,
    ) {
        let task = &mut self.proc.0[slot];
        let basename = path.rsplit('/').next().unwrap_or(path).as_bytes();
        task.comm_len = basename.len().min(task.comm.len());
        task.comm[..task.comm_len].copy_from_slice(&basename[..task.comm_len]);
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
            .0
            .get_disjoint_mut([parent, child])
            .expect("distinct task slots");
        dest.comm_len = src.comm_len;
        dest.comm = src.comm;
        dest.argv_len = src.argv_len;
        dest.argv[..src.argv_len].copy_from_slice(&src.argv[..src.argv_len]);
    }

    pub(crate) fn proc_task(
        &mut self,
        slot: usize,
        pid: usize,
        ppid: usize,
        state: u8,
        user_ticks: u64,
        start_ticks: u64,
    ) {
        debug_assert!(pid <= PROC_PID_MAX && ppid <= PROC_PID_MAX);
        let task = &mut self.proc.0[slot];
        task.pid = pid as u32;
        task.ppid = ppid as u32;
        task.state = state;
        task.user_ticks = user_ticks;
        task.start_ticks = start_ticks;
    }
}

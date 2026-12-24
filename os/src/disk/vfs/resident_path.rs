// SPDX-License-Identifier: GPL-3.0-only
//! Nonblocking namespace operations for the single-hart supervisor window.
//! An optional parent shortcut is limited to one nonpreemptible entry, with
//! fixed credentials, cwd, root and mount table. Always rewalk the leaf.
//! None always means replay via the ordinary syscall with no mutation.
use super::*;

/// A path window is invalid at the next full syscall, fault or dispatch.
/// Only regular-file create and unlink can modify the namespace in a
/// window. They cannot replace a directory on an already traversed path.
pub(crate) struct PathWindow {
    // 仅记录无外部持有者。打开文件前、换目录或进入新的调度窗口时失效。
    no_holders: bool,
    prefix: [u8; 128],
    len: usize,
    dir: Option<Located>,
    writable: bool,
}

impl PathWindow {
    pub(crate) const fn new() -> Self {
        Self {
            no_holders: false,
            prefix: [0; 128],
            len: 0,
            dir: None,
            writable: false,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.no_holders = false;
        self.dir = None;
        self.writable = false;
    }

    /// Snapshot the pathname before touching file state. A user buffer can
    /// itself be file-backed, so do not keep any borrow of it past this call.
    #[cfg_attr(target_arch = "loongarch64", inline(never))]
    #[cfg_attr(not(target_arch = "loongarch64"), inline)]
    pub(crate) fn snapshot<'a>(dst: &'a mut [u8; 128], src: &[u8]) -> Option<&'a str> {
        // 最多访问当前已检查页内的 128 字节。只对完整的 8 字节块执行
        // 零字节检测，低位对应地址较小的字节。借位可能影响后续位，
        // 但首个命中的位置一定是第一个 NUL。
        const HIGH: u64 = 0x8080_8080_8080_8080;
        const ONES: u64 = 0x0101_0101_0101_0101;
        let n = src.len().min(dst.len());
        let mut i = 0;
        let mut high = 0u64;
        while n - i >= 8 {
            let bytes = *src[i..].first_chunk::<8>()?;
            let word = u64::from_le_bytes(bytes);
            let zero = word.wrapping_sub(ONES) & !word & HIGH;
            *dst[i..].first_chunk_mut::<8>()? = bytes;
            high |= word;
            if zero != 0 {
                let end = i + (zero.trailing_zeros() / 8) as usize;
                return Self::checked_path(&dst[..end], high & HIGH == 0);
            }
            i += 8;
        }
        while i < n {
            let byte = src[i];
            if byte == 0 {
                return Self::checked_path(&dst[..i], high & HIGH == 0);
            }
            high |= u64::from(byte);
            dst[i] = byte;
            i += 1;
        }
        None
    }

    #[inline(always)]
    fn checked_path(bytes: &[u8], ascii: bool) -> Option<&str> {
        if ascii {
            // SAFETY: 所有已复制字节的最高位均为零。终止符后的内容
            // 最多会让我们多做一次校验，不会进入返回的路径。
            Some(unsafe { core::str::from_utf8_unchecked(bytes) })
        } else {
            core::str::from_utf8(bytes).ok()
        }
    }

    #[cfg_attr(target_arch = "loongarch64", inline(never))]
    #[cfg_attr(not(target_arch = "loongarch64"), inline)]
    fn prefix_matches(&self, path: &[u8]) -> bool {
        if path.len() < self.len {
            return false;
        }
        let mut i = 0;
        while self.len - i >= 8 {
            if self.prefix[i..].first_chunk::<8>() != path[i..].first_chunk::<8>() {
                return false;
            }
            i += 8;
        }
        // 尾端不足一字时允许与上一字重叠。上下界仍是已校验的前缀，
        // 一字以内不访问路径开头之前的内容。
        if i == self.len {
            true
        } else if self.len >= 8 {
            let pos = self.len - 8;
            self.prefix[pos..].first_chunk::<8>() == path[pos..].first_chunk::<8>()
        } else {
            self.prefix[..self.len] == path[..self.len]
        }
    }

    #[inline(always)]
    fn parent<'a>(
        &mut self,
        files: &FileState,
        fd: usize,
        path: &'a str,
        write: bool,
    ) -> Option<(&Located, &'a [u8])> {
        let bytes = path.as_bytes();
        if !bytes.starts_with(b"/") && fd as isize != AT_FDCWD {
            return None;
        }
        let name = if let Some(dir) = &self.dir
            && self.prefix_matches(bytes)
            && !bytes[self.len..].contains(&b'/')
        {
            let name = &bytes[self.len..];
            if matches!(name, b"" | b"." | b"..")
                || name.len() > 255
                || files.synthetic_overlay_lookup(dir.inode, name).is_some()
            {
                return None;
            }
            name
        } else {
            let (dir, name) = files.resident_parent(fd, path)?;
            // Include the final slash. The empty prefix matches only a
            // relative leaf in the same cwd.
            let n = bytes.len() - name.len();
            self.prefix.get_mut(..n)?.copy_from_slice(&bytes[..n]);
            self.len = n;
            self.clear();
            self.dir = Some(dir);
            name
        };
        let dir = self.dir.as_ref()?;
        // Within this batch only regular leaves may change. A chmod, mount,
        // cwd, credentials or inode-flag change always ends the window. Never
        // reuse a read lookup as permission to mutate a directory.
        if write && !self.writable {
            files.check_mount_write(dir.mount).ok()?;
            files.check_writable_parent(dir.inode, true).ok()?;
            files.require(dir.meta, Access::Filesystem, 3).ok()?;
            self.writable = true;
        }
        Some((dir, name))
    }
}

impl FileState {
    fn quiet_files(&self) -> bool {
        !self.extra_mounts
            && !self.inotifies.has_watches()
            && !self.fanotifies.has_marks()
            && !self.dnotifies.has_watches()
            && self.leases.idle()
            && self.record_locks.idle()
            && self.fifo_opens.is_empty()
            && self.tables[self.table_id()].users == 1
    }

    pub(crate) fn resident_close(&mut self, fd: usize) -> Option<usize> {
        let slot = self.fd(fd).ok()?.slot();
        let file = self.files[slot].as_ref()?;
        if !file.regular_seek
            || file.advisory_lock != AdvisoryLock::Unlocked
            || !matches!(file.object, Object::Node(i) if i >= FIRST_INODE && !self.is_cgroup(i))
            || !self.quiet_files()
        {
            return None;
        }
        let Object::Node(inode) = file.object else {
            return None;
        };
        // This is the last reference to a linked regular RAM file. Such
        // files cannot be epoll targets. quiet_files rules out lock state,
        // descriptor sharing and notifications. Still cancel any stale
        // permission request and release the mount after removing the fd.
        if file.references != 1
            || file.device.is_some()
            || file.nonotify
            || !self.ram.borrow().linked_regular(inode)
        {
            return self.close(fd).ok().map(|()| 0);
        }
        let mount = file.mount;
        self.clear_fd(fd, true);
        self.cgroups.close(slot);
        self.cancel_fanotify_slot(slot);
        self.retire_slot(slot);
        self.release_detached(mount);
        Some(0)
    }

    // 绝对路径从进程根开始，相对路径才需要解释目录描述符。即使父目录提示
    // 命中，末级文件也可能刚被删除或替换，仍须按本次名称重新查找。
    fn resident_parent<'a>(&self, fd: usize, path: &'a str) -> Option<(Located, &'a [u8])> {
        let paths = &self.paths[self.fs_index];
        let (base, rel) = if let Some(rel) = path.strip_prefix('/') {
            (paths.root, rel)
        } else if fd as isize == AT_FDCWD {
            (paths.cwd, path)
        } else {
            return None;
        };
        let ram = self.ram.borrow();
        let mut lower = self.directory_index.borrow_mut();
        let mut parent = if base.inode >= FIRST_INODE {
            ram.metadata(base.inode).ok()?
        } else if base.inode == ext4::ROOT {
            lower.cached_metadata(base.inode)?
        } else {
            return None;
        };
        let mut components = rel.as_bytes().split(|&c| c == b'/').peekable();
        while let Some(name) = components.next() {
            if matches!(name, b"" | b"." | b"..")
                || name.len() > 255
                || (parent.inode == ext4::ROOT && name == b"proc")
                || self.synthetic_overlay_lookup(parent.inode, name).is_some()
            {
                return None;
            }
            self.search(parent, Access::Filesystem).ok()?;
            if components.peek().is_none() {
                return (parent.inode >= FIRST_INODE).then_some((
                    Located {
                        meta: parent,
                        mount: base.mount,
                    },
                    name,
                ));
            }
            parent = if let Some(ino) = ram.child(parent.inode, name) {
                ram.metadata(ino).ok()?
            } else if parent.inode < FIRST_INODE {
                lower.cached_child(parent.inode, name)?
            } else {
                return None;
            };
        }
        None
    }

    /// Only plain RAM files can be answered without following links, touching
    /// a device or consulting a special filesystem. Search the parent, but
    /// stat does not require permission to read the contents of the leaf.
    fn resident_named_metadata(
        &self,
        window: &mut PathWindow,
        fd: usize,
        path: &str,
        flags: usize,
    ) -> Option<Located> {
        const SIMPLE: usize = 0x100 | 0x800 | 0x1000; // NOFOLLOW, NO_AUTOMOUNT, EMPTY_PATH
        if flags & !SIMPLE != 0 || !self.quiet_files() {
            return None;
        }
        let (dir, name) = window.parent(self, fd, path, false)?;
        self.search(dir.meta, Access::Filesystem).ok()?;
        if self.is_cgroup(dir.inode) {
            return None;
        }
        let ram = self.ram.borrow();
        let inode = ram.child(dir.inode, name)?;
        let meta = ram.metadata(inode).ok()?;
        if !meta.is_file() || self.is_cgroup(inode) {
            return None;
        }
        Some(Located {
            meta,
            mount: dir.mount,
        })
    }

    #[inline(always)]
    pub(crate) fn resident_stat_at(
        &self,
        window: &mut PathWindow,
        fd: usize,
        path: &str,
        flags: usize,
    ) -> Option<[u8; 128]> {
        if path.is_empty() {
            return if flags == 0x1000 {
                self.resident_stat(fd)
            } else {
                None
            };
        }
        let node = self.resident_named_metadata(window, fd, path, flags)?;
        Some(encode_stat(node.meta, self.stat_device(node.inode)))
    }

    #[inline(always)]
    pub(crate) fn resident_statx_at(
        &self,
        window: &mut PathWindow,
        fd: usize,
        path: &str,
        flags: usize,
        mask: usize,
    ) -> Option<[u8; 256]> {
        if path.is_empty() {
            return self.resident_statx(fd, flags, mask);
        }
        if mask & 0x8000_0000 != 0 {
            return None;
        }
        Some(self.statx_record(self.resident_named_metadata(window, fd, path, flags)?))
    }

    // Both paths have resolved the mount and a regular RAM file. quiet_files
    // excludes all observers. Set just the live part of the name in place.
    fn install_regular(&mut self, fd: usize, dir: &Located, name: &[u8], inode: u32, flags: usize) {
        let slot = self.install_at(fd, Object::Node(inode), flags, dir.mount);
        self.files[slot].as_mut().unwrap().regular_seek = true;
        self.open_names[slot].set_parts(dir.inode, name);
    }

    // 进入窗口时可能已有打开文件、正在执行的程序或挂载的设备。
    // 任一 RAM 对象被占用时仍按 inode 逐一检查。窗口内只有 openat
    // 会新增文件描述符，换进程、exec、ioctl 等操作一定结束窗口。
    #[inline(never)]
    fn no_ram_holders(&self) -> bool {
        !self.proc.keeps_image(|ino| ino >= FIRST_INODE)
            && !self.pipes.has_fifo(|ino| ino >= FIRST_INODE)
            && !self.loops.uses_any(|ino| ino >= FIRST_INODE)
            && !self.files[..self.open_end]
                .iter()
                .flatten()
                .any(|f| f.object.inode().is_some_and(|ino| ino >= FIRST_INODE))
    }

    // 只处理已检查粘滞位、挂载点、监听和不可变标志的普通文件主目录项。
    // 常规 collect 仍检查所有链接、映射和页引用，最后一次释放时才退还配额。
    #[inline]
    fn detach_regular(
        &mut self,
        parent: u32,
        hit: ram::Found,
        inode: u32,
        now: (i64, u32),
    ) -> Option<usize> {
        let unlinked_parent = {
            let mut ram = self.ram.borrow_mut();
            ram.detach_found(hit).ok()?;
            ram.touch_times(parent, true, true, Some(now));
            ram.collect(inode).filter(|&p| ram.unlinked(p))
        };
        if let Some(p) = unlinked_parent {
            self.collect(p);
        }
        Some(0)
    }

    pub(crate) fn resident_path<U: User>(
        &mut self,
        window: &mut PathWindow,
        op: usize,
        [dirfd, _, flags, mode, ..]: [usize; 6],
        path: &str,
        now: (i64, u32),
    ) -> Option<usize> {
        const ALLOWED: usize = 3 | O_CREAT | O_EXCL | O_TRUNC | O_LARGEFILE | O_CLOEXEC;
        let read_only = op == 56 && flags & !(O_LARGEFILE | O_CLOEXEC) == 0;
        match op {
            56 if read_only => (),
            56 if flags & O_CREAT != 0 && flags & !ALLOWED == 0 && flags & 3 != 3 => (),
            35 if flags == 0 => (),
            _ => return None,
        }
        if !self.quiet_files() {
            return None;
        }
        if op == 56 {
            window.no_holders = false;
        }
        let (dir, name) = window.parent(self, dirfd, path, !read_only)?;
        if read_only {
            // The window requires a RAM parent, no synthetic leaf, mounts,
            // leases or observers. Recheck search and read permissions on
            // each call. Symlinks and special nodes need the full resolver.
            self.search(dir.meta, Access::Filesystem).ok()?;
            if self.is_cgroup(dir.inode) {
                return None;
            }
            // As in open_path, a full descriptor table precedes ENOENT.
            let fd = self.next_open_fd::<U>().ok()?;
            let meta = {
                let ram = self.ram.borrow();
                let Some(ino) = ram.child(dir.inode, name) else {
                    return Some(ENOENT as usize);
                };
                ram.metadata(ino).ok()?
            };
            if !meta.is_file() || self.is_cgroup(meta.inode) {
                return None;
            }
            self.require(meta, Access::Filesystem, 4).ok()?;
            self.install_regular(fd, dir, name, meta.inode, flags);
            return Some(fd);
        }
        let key = ram::ChildName::new(dir.inode, name);
        let hit = self.ram.borrow().find(key);
        if op == 56 {
            if hit.is_some() {
                return None; // truncation, symlinks, exclusive opens, etc.
            }
            let fd = self.next_open_fd::<U>().ok()?;
            let inode = self
                .create_ram(dir.meta, key, mode as u16, Some(now))
                .ok()?;
            self.install_regular(fd, dir, name, inode, flags & !(O_CREAT | O_EXCL | O_TRUNC));
            return Some(fd);
        }
        let hit = hit?;
        let (inode, uid) = {
            let ram = self.ram.borrow();
            if ram.is_append(dir.inode) {
                return None;
            }
            ram.removable_regular(hit.entry)?
        };
        self.check_sticky_owner(&dir.meta, uid).ok()?;
        self.check_unmounted(inode).ok()?;
        let parent = dir.inode;
        if !hit.entry.is_alias() {
            if !window.no_holders {
                window.no_holders = self.no_ram_holders();
            }
            if window.no_holders {
                return self.detach_regular(parent, hit, inode, now);
            }
        }
        self.detach_ram(parent, name, inode, false, hit, Some(now))
            .ok()
    }
}

// The inactive bytes in a reused descriptor slot are not part of its name.
#[test]
fn shorter_open_name_keeps_the_same_identity_as_a_fresh_lookup() {
    let mut name = OpenName::from_parts(5, b"abcdef");
    name.set_parts(5, b"x");
    assert!(name == OpenName::from_parts(5, b"x"));
    assert!(name != OpenName::from_parts(6, b"x"));
    assert!(name != OpenName::from_parts(5, b"xb"));
    assert!(name != OpenName::from_parts(5, b"y"));
}

#[test]
fn short_names_stop_at_the_first_nul_and_never_cross_the_checked_slice() {
    let mut copy = [0u8; 128];
    let mut source = *b"/tmp/old\0abc";
    let saved = PathWindow::snapshot(&mut copy, &source).unwrap();
    source[5] = b'x';
    assert_eq!(saved, "/tmp/old");
    assert_eq!(PathWindow::snapshot(&mut copy, &source[..8]), None);
    assert_eq!(PathWindow::snapshot(&mut copy, b"\0\xff"), Some(""));
    assert_eq!(PathWindow::snapshot(&mut copy, b"\xff\0"), None);
    assert_eq!(
        PathWindow::snapshot(&mut copy, "目录\0".as_bytes()),
        Some("目录")
    );
    let mut full = [b'a'; 129];
    full[128] = 0;
    assert_eq!(PathWindow::snapshot(&mut copy, &full), None);
    full[127] = 0;
    assert_eq!(PathWindow::snapshot(&mut copy, &full).unwrap().len(), 127);
}

#[test]
fn path_snapshot_matches_first_nul_for_every_page_tail() {
    // 覆盖短尾、非对齐、借位传播、跨字多字节字符和 NUL 后的非法字节。
    let mut dst = [0u8; 128];
    for off in 0..8 {
        for len in 0..=128 {
            let mut data = [1u8; 144];
            let src = &mut data[off..off + 136];
            src[len] = 0;
            src[len + 2] = 0xff;
            let expected = core::str::from_utf8(&src[..len]).ok();
            assert_eq!(PathWindow::snapshot(&mut dst, &src[..len]), None);
            assert_eq!(
                PathWindow::snapshot(&mut dst, src),
                if len < 128 { expected } else { None }
            );
        }
    }
    for off in 0..16 {
        let mut data = [b'a'; 32];
        data[off..off + 6].copy_from_slice("中文".as_bytes());
        data[off + 6] = 0;
        data[off + 7] = 0xff;
        assert_eq!(
            PathWindow::snapshot(&mut dst, &data),
            core::str::from_utf8(&data[..off + 6]).ok()
        );
        data[off + 5] = 0;
        assert_eq!(PathWindow::snapshot(&mut dst, &data), None);
    }
}

#[test]
fn path_prefix_compares_every_byte_and_rejects_shorter_names() {
    let mut window = PathWindow::new();
    let mut path = [b'a'; 129];
    window.prefix.fill(b'a');
    for len in 0..=128 {
        window.len = len;
        assert!(window.prefix_matches(&path[..len]));
        if len != 0 {
            assert!(!window.prefix_matches(&path[..len - 1]));
        }
        for i in 0..=len {
            path[i] = b'b';
            assert_eq!(window.prefix_matches(&path), i == len);
            path[i] = b'a';
        }
    }
}

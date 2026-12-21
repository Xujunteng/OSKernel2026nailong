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
    prefix: [u8; 128],
    len: usize,
    dir: Option<Located>,
    writable: bool,
}

impl PathWindow {
    pub(crate) const fn new() -> Self {
        Self {
            prefix: [0; 128],
            len: 0,
            dir: None,
            writable: false,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.dir = None;
        self.writable = false;
    }

    /// Snapshot the pathname before touching file state. A user buffer can
    /// itself be file-backed, so do not keep any borrow of it past this call.
    #[inline]
    pub(crate) fn snapshot<'a>(dst: &'a mut [u8; 128], src: &[u8]) -> Option<&'a str> {
        let mut high = 0;
        for (i, (&byte, out)) in src.iter().zip(dst.iter_mut()).enumerate() {
            if byte == 0 {
                let path = &dst[..i];
                return if high < 128 {
                    // SAFETY: the OR of every byte copied has no high bit.
                    Some(unsafe { core::str::from_utf8_unchecked(path) })
                } else {
                    core::str::from_utf8(path).ok()
                };
            }
            high |= byte;
            *out = byte;
        }
        None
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
            && bytes.starts_with(&self.prefix[..self.len])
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
        self.detach_ram(dir.inode, name, inode, false, hit, Some(now))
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

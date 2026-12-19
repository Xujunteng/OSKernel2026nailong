// SPDX-License-Identifier: GPL-3.0-only
//! Nonblocking namespace operations for the single-hart supervisor window.
//! Only the immutable lower cache may survive a call. Rewalk live RAM
//! dentries and recheck credentials, permissions, mounts and fd limits.
//! None always means replay via the ordinary syscall with no mutation.
use super::*;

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
        let file = self.files[self.fd(fd).ok()?.slot()].as_ref()?;
        if !file.regular_seek
            || file.advisory_lock != AdvisoryLock::Unlocked
            || !matches!(file.object, Object::Node(i) if i >= FIRST_INODE && !self.is_cgroup(i))
            || !self.quiet_files()
        {
            return None;
        }
        // Use close_inner, including final reference release and fd reuse.
        self.close(fd).ok().map(|()| 0)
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

    pub(crate) fn resident_path<U: User>(
        &mut self,
        op: usize,
        [dirfd, _, flags, mode, ..]: [usize; 6],
        path: &str,
        now: (i64, u32),
    ) -> Option<usize> {
        const ALLOWED: usize = 3 | O_CREAT | O_EXCL | O_TRUNC | O_LARGEFILE | O_CLOEXEC;
        match op {
            56 if flags & O_CREAT != 0 && flags & !ALLOWED == 0 && flags & 3 != 3 => (),
            35 if flags == 0 => (),
            _ => return None,
        }
        if !self.quiet_files() {
            return None;
        }
        let (dir, name) = self.resident_parent(dirfd, path)?;
        self.check_mount_write(dir.mount).ok()?;
        self.check_writable_parent(dir.inode, true).ok()?;
        self.require(dir.meta, Access::Filesystem, 3).ok()?;
        let entry = self.ram.borrow().entry(dir.inode, name);
        if op == 56 {
            if entry.is_some() {
                return None; // truncation, symlinks, exclusive opens, etc.
            }
            let fd = self.next_open_fd::<U>().ok()?;
            let inode = self
                .create_ram(dir.meta, name, mode as u16, Some(now))
                .ok()?;
            // From here on the new file is committed. A live inode always
            // has metadata; never hand a committed request back for replay.
            let meta = self.ram.borrow().metadata(inode).expect("fresh RAM file");
            self.install_open_node(
                fd,
                Located {
                    meta,
                    mount: dir.mount,
                },
                flags & !(O_CREAT | O_EXCL | O_TRUNC),
                false,
                true,
                OpenName::from_parts(dir.inode, name),
            );
            return Some(fd);
        }
        let entry = entry?;
        let meta = {
            let ram = self.ram.borrow();
            let ino = ram.entry_inode(entry)?;
            let meta = ram.metadata(ino).ok()?;
            if !meta.is_file()
                || ram.is_immutable(ino)
                || ram.is_append(ino)
                || ram.is_append(dir.inode)
            {
                return None;
            }
            meta
        };
        self.check_sticky(dir.meta, meta).ok()?;
        self.check_unmounted(meta.inode).ok()?;
        self.detach_ram(dir.inode, name, meta, entry, Some(now))
            .ok()
    }
}

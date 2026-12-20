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
}

impl PathWindow {
    pub(crate) const fn new() -> Self {
        Self {
            prefix: [0; 128],
            len: 0,
            dir: None,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.dir = None;
    }

    fn parent<'a>(
        &mut self,
        files: &FileState,
        fd: usize,
        path: &'a str,
    ) -> Option<(Located, &'a [u8])> {
        let bytes = path.as_bytes();
        if !bytes.starts_with(b"/") && fd as isize != AT_FDCWD {
            return None;
        }
        if let Some(dir) = self.dir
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
            return Some((dir, name));
        }
        let (dir, name) = files.resident_parent(fd, path)?;
        self.clear();
        // The key includes the last slash. A relative leaf without a slash
        // can only hit another relative leaf in this same cwd.
        let n = bytes.len() - name.len();
        if n <= self.prefix.len() {
            self.prefix[..n].copy_from_slice(&bytes[..n]);
            self.len = n;
            self.dir = Some(dir);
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
        let (dir, name) = window.parent(self, dirfd, path)?;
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
            self.install_open_node(
                fd,
                Located {
                    meta,
                    mount: dir.mount,
                },
                flags,
                false,
                false,
                OpenName::from_parts(dir.inode, name),
            );
            return Some(fd);
        }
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
            // create_ram always installs a regular file. No filesystem
            // notification can be active in this private-table path.
            let slot = self.install(
                fd,
                Object::Node(inode),
                flags & !(O_CREAT | O_EXCL | O_TRUNC),
            );
            let file = self.files[slot].as_mut().unwrap();
            file.regular_seek = true;
            file.mount = dir.mount;
            self.open_names[slot].set_parts(dir.inode, name);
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

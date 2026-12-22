// SPDX-License-Identifier: GPL-3.0-only
//! File references used by VM faults independently of the descriptor table.
use super::{
    EIO, EROFS, Ext4, FIRST_INODE, FilePage, FileState, OpenName, RamStorage, ReadAt, Result, errno,
};
use super::{ext4, ram::BLOCK, runtime::RuntimeFile};
use alloc::{boxed::Box, vec::Vec};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FileIdentity {
    Ram(u64),
    Disk(u32),
}

enum Source {
    Ram,
    Ext4(Box<[ext4::MappedFile; 1]>),
    Runtime(RuntimeFile, u64),
    Snapshot(Box<[u8]>),
}

// One record per VM source (shared by fork and split VMAs). Slot reuse
// cannot identify a different mapping because the key is never recycled.
pub(super) struct MappingRef {
    pub(super) key: u64,
    pub(super) path: super::PathRef,
    pub(super) name: OpenName,
    pub(super) writable: bool,
    // mmap holds the open description even after close. Its original write
    // access is independent of MAP_PRIVATE and the current page permissions.
    pub(super) opened_for_write: bool,
    pub(super) deleted: bool,
}

pub(crate) struct MappingSource {
    ram: &'static RamStorage,
    // VM cache keys and page ownership use the backing inode.
    backing_inode: u32,
    logical: u32,
    pub(super) key: u64,
    identity: FileIdentity,
    source: Source,
    pub(crate) shared: bool,
    pub(crate) may_write: bool,
    pub(crate) may_exec: bool,
}

impl MappingSource {
    pub(crate) fn inode(&self) -> u32 {
        self.logical
    }

    pub(crate) fn identity(&self) -> FileIdentity {
        self.identity
    }

    pub(crate) fn is_ram(&self) -> bool {
        matches!(self.source, Source::Ram)
    }

    pub(crate) fn size(&self) -> u64 {
        match &self.source {
            Source::Ram => self.ram.borrow().file_size(self.backing_inode),
            Source::Ext4(file) => file[0].size(),
            Source::Runtime(_, size) => *size,
            Source::Snapshot(data) => data.len() as u64,
        }
    }

    pub(crate) fn read_page(
        &self,
        offset: usize,
        bytes: &mut [u8; BLOCK],
        read_ext4: impl FnOnce(
            &ext4::MappedFile,
            u64,
            &mut [u8; BLOCK],
        ) -> core::result::Result<(), ext4::Error>,
    ) -> Result<()> {
        if !offset.is_multiple_of(BLOCK) {
            return Err(super::EINVAL);
        }
        let size = self.size();
        if offset as u64 >= size {
            return Err(-6); // ENXIO: beyond EOF
        }
        if let Source::Ext4(file) = &self.source {
            return read_ext4(&file[0], offset as u64, bytes).map_err(errno);
        }
        let expected = (size - offset as u64).min(BLOCK as u64) as usize;
        let count = match &self.source {
            Source::Ram => {
                self.ram
                    .borrow()
                    .read(self.backing_inode, offset as u64, &mut bytes[..expected])?
            }
            Source::Runtime(file, _) => file.read(offset as u64, &mut bytes[..expected]),
            Source::Snapshot(data) => {
                let start = offset.min(data.len());
                let end = (start + expected).min(data.len());
                let n = end - start;
                bytes[..n].copy_from_slice(&data[start..end]);
                n
            }
            Source::Ext4(_) => unreachable!(),
        };
        bytes[expected..].fill(0);
        (count == expected).then_some(()).ok_or(EIO)
    }

    /// A speculative pin must never perform disk I/O or allocate file data.
    pub(crate) fn pin_cached_block(&self, offset: usize) -> Option<FilePage> {
        if !self.is_ram() {
            return None;
        }
        self.ram
            .borrow_mut()
            .pin_cached_block(self.backing_inode, offset)
    }

    pub(crate) fn pin_page(
        &self,
        offset: usize,
        read_ext4: impl FnOnce(
            &ext4::MappedFile,
            u64,
            &mut [u8; BLOCK],
        ) -> core::result::Result<(), ext4::Error>,
    ) -> Result<FilePage> {
        if !offset.is_multiple_of(BLOCK) {
            return Err(super::EINVAL);
        }
        if offset as u64 >= self.size() {
            return Err(-6);
        }
        match self.source {
            Source::Ram => self.ram.borrow_mut().map_ram(self.backing_inode, offset),
            _ => self
                .ram
                .borrow_mut()
                .map_disk(self.backing_inode, offset as u64, |out| {
                    // Only immutable sources enter this closure. They never borrow RAM.
                    self.read_page(offset, out, read_ext4)
                }),
        }
    }

    #[cfg(target_arch = "riscv64")]
    pub(crate) fn retain_page(&self, page: FilePage) {
        self.ram.borrow_mut().retain(page);
    }

    pub(crate) fn release_page(&self, page: FilePage) {
        // The durable mapping holds the RAM inode until its resident pages drop.
        self.ram.borrow_mut().release(page);
    }
}

// A hole punch retires only the original cache pages. In particular,
// detached MAP_PRIVATE copies and pages beyond the hole must survive.
#[derive(Clone, Copy)]
pub(crate) enum FileInvalidation {
    Truncate(u64, usize),
    Removed,
}

impl FileInvalidation {
    pub(crate) fn matches(
        self,
        source: &MappingSource,
        offset: usize,
        pin: Option<FilePage>,
    ) -> bool {
        match self {
            Self::Truncate(id, first) => {
                offset >= first && source.identity() == FileIdentity::Ram(id)
            }
            Self::Removed => pin.is_some_and(|page| source.ram.borrow().retired(page)),
        }
    }
}

impl FileState {
    // The mapping retains its own open mode and mount after close(fd).
    // The caller revokes retired pins in every address space before user return.
    pub(crate) fn remove_mapped<U: super::User>(
        &self,
        source: &MappingSource,
        offset: usize,
        len: usize,
    ) -> Result<()> {
        if !source.shared || !source.may_write {
            return Err(-13); // EACCES
        }
        if !source.is_ram() {
            return Err(-95); // EOPNOTSUPP
        }
        let mapping = self
            .mapping_refs
            .iter()
            .find(|r| r.key == source.key)
            .ok_or(super::EINVAL)?;
        self.check_mount_write(mapping.path.mount)?;
        self.check_tmpfs_writable(source.backing_inode)?;
        let end = offset.checked_add(len).ok_or(-27isize)?;
        self.ram.borrow_mut().fallocate(
            source.backing_inode,
            offset as u64..end as u64,
            super::ram::FallocateMode::PunchHole,
            U::realtime(),
            0, // PunchHole cannot reserve space.
        )?;
        Ok(())
    }

    pub(crate) fn map_source_prot<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        shared: bool,
        prot: u8,
    ) -> Result<MappingSource> {
        let (_, file) = self.open_file(fd)?;
        if prot & 4 != 0 && self.mount_flags(file.mount) & super::mount::MS_NOEXEC != 0 {
            return Err(-1); // EPERM before any copy-up or mapping reservation.
        }
        self.map_source(fs, fd, shared, prot & 2 != 0)
    }

    pub(crate) fn map_source<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        shared: bool,
        writable: bool,
    ) -> Result<MappingSource> {
        let (meta, may_write) = self.mapping_metadata(fs, fd, shared && writable)?;
        let inode = meta.inode;
        if self.is_cgroup(inode) {
            return Err(super::ENODEV);
        }
        let (slot, open) = self.open_file(fd)?;
        let logical = open.object.inode().ok_or(super::ENODEV)?;
        let name = self.open_names[slot];
        let key = self.next_mapping_key;
        let next = key.checked_add(1).ok_or(super::ENOMEM)?;
        self.mapping_refs
            .try_reserve(1)
            .map_err(|_| super::ENOMEM)?;
        let (source, identity) = if inode >= FIRST_INODE {
            let id = self
                .ram
                .borrow_mut()
                .retain_mapping(inode, shared && may_write)?;
            (Source::Ram, FileIdentity::Ram(id))
        } else if super::ext2::contains(inode) {
            if shared && writable {
                return Err(if self.ext2_mount.borrow().writable() {
                    super::ENODEV
                } else {
                    EROFS
                });
            }
            let size = usize::try_from(meta.size).map_err(|_| super::ENOMEM)?;
            if size > 16 * 1024 * 1024 {
                return Err(super::ENOMEM);
            }
            let mut data = Vec::new();
            data.try_reserve_exact(size).map_err(|_| super::ENOMEM)?;
            data.resize(size, 0);
            if size != 0 {
                let read = self.ext2_mount.borrow().read_file(
                    &mut self.ext2_media()?,
                    inode,
                    0,
                    &mut data,
                )?;
                if read != size {
                    return Err(EIO);
                }
            }
            (
                Source::Snapshot(data.into_boxed_slice()),
                FileIdentity::Disk(inode),
            )
        } else {
            if shared && writable {
                return Err(EROFS);
            }
            let source = match self.runtime_file(inode) {
                Some(file) => Source::Runtime(file, meta.size),
                None => {
                    let mut source = Vec::new();
                    source.try_reserve_exact(1).map_err(|_| -12isize)?;
                    source.push(self.directory_index.get_mut().mapped_file(fs, inode)?);
                    let source = source
                        .into_boxed_slice()
                        .try_into()
                        .unwrap_or_else(|_| unreachable!());
                    Source::Ext4(source)
                }
            };
            (source, FileIdentity::Disk(inode))
        };
        self.next_mapping_key = next;
        self.mapping_refs.push(MappingRef {
            key,
            path: super::PathRef {
                inode: logical,
                mount: open.mount,
            },
            name,
            writable: shared && may_write,
            opened_for_write: open.flags & 3 == 2,
            deleted: (super::overlay::contains(logical) && self.overlay_unlinked(logical))
                || (super::ext2::contains(logical)
                    && self.ext2_media().is_ok_and(|mut disk| {
                        self.ext2_mount.borrow().is_unlinked(&mut disk, logical)
                    })),
        });
        Ok(MappingSource {
            backing_inode: inode,
            logical,
            key,
            ram: self.ram,
            identity,
            source,
            shared,
            may_exec: self.mount_flags(open.mount) & super::mount::MS_NOEXEC == 0,
            may_write: !shared || (inode >= FIRST_INODE && may_write),
        })
    }

    pub(crate) fn release_mapping(&mut self, source: &MappingSource) {
        // 映射可能比原 fd 活得更久。按映射键释放，避免误伤复用同一 fd 的新文件。
        let Some(index) = self.mapping_refs.iter().position(|r| r.key == source.key) else {
            return;
        };
        let held = self.mapping_refs.swap_remove(index);
        if let FileIdentity::Ram(identity) = source.identity {
            let last = self.ram.borrow_mut().release_mapping(
                source.backing_inode,
                identity,
                source.shared && source.may_write,
            );
            // An open logical file may still reference a now nameless upper.
            // Let collect_overlay release it after its last logical owner.
            if last
                && !(super::overlay::contains(source.logical)
                    && self.overlay_real_inode(source.logical) == Ok(source.backing_inode))
            {
                self.collect(source.backing_inode);
            }
        }
        if super::ext2::contains(source.backing_inode) {
            self.collect(source.backing_inode);
        }
        if super::overlay::contains(source.logical) {
            self.collect_overlay(source.logical);
            self.collect_overlay(held.name.parent);
        }
        self.release_detached(held.path.mount);
    }
}

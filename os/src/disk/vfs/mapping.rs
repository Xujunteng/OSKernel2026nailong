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
}

pub(crate) struct MappingSource {
    ram: &'static RamStorage,
    // VM cache keys and page ownership use the backing inode.
    inode: u32,
    logical: u32,
    pub(super) name: OpenName,
    identity: FileIdentity,
    source: Source,
    pub(crate) shared: bool,
    pub(crate) may_write: bool,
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
            Source::Ram => self.ram.borrow().file_size(self.inode),
            Source::Ext4(file) => file[0].size(),
            Source::Runtime(_, size) => *size,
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
        let count = match self.source {
            Source::Ram => {
                self.ram
                    .borrow()
                    .read(self.inode, offset as u64, &mut bytes[..expected])?
            }
            Source::Runtime(file, _) => file.read(offset as u64, &mut bytes[..expected]),
            Source::Ext4(_) => unreachable!(),
        };
        bytes[expected..].fill(0);
        (count == expected).then_some(()).ok_or(EIO)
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
            Source::Ram => self.ram.borrow_mut().map_ram(self.inode, offset),
            _ => self
                .ram
                .borrow_mut()
                .map_disk(self.inode, offset as u64, |out| {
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

impl FileState {
    pub(crate) fn map_source<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        shared: bool,
        writable: bool,
    ) -> Result<MappingSource> {
        let (meta, may_write) = self.mapping_metadata(fs, fd, shared && writable)?;
        let inode = meta.inode;
        let (slot, open) = self.open_file(fd)?;
        let logical = open.object.inode().ok_or(super::ENODEV)?;
        let name = self.open_names[slot];
        let (source, identity) = if inode >= FIRST_INODE {
            let id = self
                .ram
                .borrow_mut()
                .retain_mapping(inode, shared && may_write)?;
            (Source::Ram, FileIdentity::Ram(id))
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
        Ok(MappingSource {
            inode,
            logical,
            name,
            ram: self.ram,
            identity,
            source,
            shared,
            may_write: !shared || (inode >= FIRST_INODE && may_write),
        })
    }

    pub(crate) fn release_mapping(&mut self, source: &MappingSource) {
        if let FileIdentity::Ram(identity) = source.identity {
            let last = self.ram.borrow_mut().release_mapping(
                source.inode,
                identity,
                source.shared && source.may_write,
            );
            if last {
                self.collect(source.inode);
            }
        }
    }
}

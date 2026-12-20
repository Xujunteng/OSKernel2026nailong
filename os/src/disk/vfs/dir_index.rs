// SPDX-License-Identifier: GPL-3.0-only
//! Cache checked, immutable EXT4 entries during a suite case.
use super::{Ext4, Metadata, ReadAt, Result, errno, ext4::MappedFile};

const SLOTS: usize = 4096;
const NAME_BYTES: usize = 128 * 1024;
const LOOKUPS: usize = 64;
const NODES: usize = 64;
const WAYS: usize = 2;
const LOOKUP_NAME: usize = 48;
const FILES: usize = 16;

struct Lookup {
    directory: u32,
    name: [u8; LOOKUP_NAME],
    len: u8,
    metadata: Metadata,
}

#[derive(Clone, Copy)]
struct Entry {
    inode: u32,
    hash: u32,
    start: u32,
    len: u8,
}

impl Entry {
    const EMPTY: Self = Self {
        inode: 0,
        hash: 0,
        start: 0,
        len: 0,
    };
}

pub(super) struct DirIndex {
    directory: Option<u32>,
    complete: bool,
    names: [u8; NAME_BYTES],
    used: usize,
    entries: [Entry; SLOTS],
    recent: [Option<Lookup>; LOOKUPS],
    nodes: [Option<Metadata>; NODES],
    files: [Option<MappedFile>; FILES],
}

impl DirIndex {
    pub(super) const fn new() -> Self {
        Self {
            directory: None,
            complete: false,
            names: [0; NAME_BYTES],
            used: 0,
            entries: [Entry::EMPTY; SLOTS],
            recent: [const { None }; LOOKUPS],
            nodes: [None; NODES],
            files: [None; FILES],
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.directory = None;
        self.recent.fill_with(|| None);
        self.nodes.fill(None);
        self.files.fill(None);
    }

    fn cached_file(&self, inode: u32) -> Option<MappedFile> {
        self.files[inode as usize % FILES].filter(|file| file.metadata().inode == inode)
    }

    fn cache_metadata(&mut self, metadata: Metadata) {
        let set = (metadata.inode as usize % (NODES / WAYS)) * WAYS;
        for index in set..set + WAYS {
            if self.nodes[index].is_some_and(|entry| entry.inode == metadata.inode) {
                self.nodes[index] = Some(metadata);
                self.nodes.swap(set, index);
                return;
            }
        }
        self.nodes[set + 1] = self.nodes[set];
        self.nodes[set] = Some(metadata);
    }

    pub(super) fn cached_metadata(&mut self, inode: u32) -> Option<Metadata> {
        if let Some(file) = self.cached_file(inode) {
            return Some(file.metadata());
        }
        let set = (inode as usize % (NODES / WAYS)) * WAYS;
        for index in set..set + WAYS {
            if let Some(metadata) = self.nodes[index].filter(|entry| entry.inode == inode) {
                self.nodes.swap(set, index);
                return Some(metadata);
            }
        }
        None
    }

    /// Reuse validated immutable EXT4 inode metadata across path walks and
    /// directory search permission checks.
    pub(super) fn metadata<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
    ) -> Result<Metadata> {
        if let Some(metadata) = self.cached_metadata(inode) {
            return Ok(metadata);
        }
        let metadata = fs.metadata(inode).map_err(errno)?;
        self.cache_metadata(metadata);
        Ok(metadata)
    }

    /// Keep a checked regular inode and its extent root across sequential
    /// I/O, fstat and mmap. The primary EXT4 volume is immutable for this case.
    pub(super) fn mapped_file<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
    ) -> Result<MappedFile> {
        if let Some(file) = self.cached_file(inode) {
            return Ok(file);
        }
        let file = fs.mapped_file(inode).map_err(errno)?;
        self.files[inode as usize % FILES] = Some(file);
        Ok(file)
    }

    pub(super) fn cached_child(&mut self, directory: u32, name: &[u8]) -> Option<Metadata> {
        let set = ((hash(name) as usize ^ directory as usize) % (LOOKUPS / WAYS)) * WAYS;
        for index in set..set + WAYS {
            if let Some(entry) = &self.recent[index]
                && entry.directory == directory
                && &entry.name[..usize::from(entry.len)] == name
            {
                let metadata = entry.metadata;
                self.recent.swap(set, index);
                return Some(metadata);
            }
        }
        None
    }

    /// Reuse validated immutable lower entries across path walks, including
    /// ancestor components in small directories. Overlays are resolved first.
    pub(super) fn child<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        directory: u32,
        name: &[u8],
    ) -> Result<Metadata> {
        if let Some(metadata) = self.cached_child(directory, name) {
            return Ok(metadata);
        }
        // A hit already proves the parent was a checked directory. Only a
        // miss needs to inspect it again to decide whether to index a large one.
        let parent = self.metadata(fs, directory)?;
        if !parent.is_directory() {
            return Err(super::ENOTDIR);
        }
        let indexed = if parent.size > 4096 {
            self.lookup(fs, parent, name)?
        } else {
            None
        };
        let metadata = match indexed {
            Some(inode) => self.metadata(fs, inode.ok_or(super::ENOENT)?)?,
            None => {
                let metadata = fs.child(directory, name).map_err(errno)?;
                self.cache_metadata(metadata);
                metadata
            }
        };
        let set = ((hash(name) as usize ^ directory as usize) % (LOOKUPS / WAYS)) * WAYS;
        if name.len() <= LOOKUP_NAME {
            let mut saved = [0; LOOKUP_NAME];
            saved[..name.len()].copy_from_slice(name);
            self.recent[set + 1] = self.recent[set].take();
            self.recent[set] = Some(Lookup {
                directory,
                name: saved,
                len: name.len() as u8,
                metadata,
            });
        }
        Ok(metadata)
    }

    /// Some(None) means the complete checked directory has no matching name.
    /// None requests the original checked linear walk if the cache is too small.
    fn lookup<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        directory: Metadata,
        name: &[u8],
    ) -> Result<Option<Option<u32>>> {
        if self.directory != Some(directory.inode) {
            self.directory = None;
            self.entries.fill(Entry::EMPTY);
            self.used = 0;
            let end = fs
                .read_directory(directory.inode, 0, |entry| {
                    self.insert(entry.name, entry.inode)
                })
                .map_err(errno)?;
            self.complete = end == directory.size;
            self.directory = Some(directory.inode);
        }
        Ok(self.complete.then(|| self.find(name)))
    }

    fn insert(&mut self, name: &[u8], inode: u32) -> bool {
        let Some(end) = self
            .used
            .checked_add(name.len())
            .filter(|&end| end <= NAME_BYTES)
        else {
            return false;
        };
        let hash = hash(name);
        let Some(slot) = Self::probe(hash).find(|&slot| self.entries[slot].inode == 0) else {
            return false;
        };
        self.names[self.used..end].copy_from_slice(name);
        self.entries[slot] = Entry {
            inode,
            hash,
            start: self.used as u32,
            len: name.len() as u8,
        };
        self.used = end;
        true
    }

    fn find(&self, name: &[u8]) -> Option<u32> {
        let hash = hash(name);
        // Preserve the original directory walk's selection if a damaged image
        // happens to contain duplicate names with otherwise checked records.
        let mut result = None;
        for slot in Self::probe(hash) {
            let entry = self.entries[slot];
            if entry.inode == 0 {
                break;
            }
            let start = entry.start as usize;
            if entry.hash == hash && &self.names[start..start + usize::from(entry.len)] == name {
                result = Some(entry.inode);
            }
        }
        result
    }

    fn probe(hash: u32) -> impl Iterator<Item = usize> {
        (0..SLOTS).map(move |offset| (hash as usize + offset) % SLOTS)
    }
}

fn hash(name: &[u8]) -> u32 {
    name.iter().fold(2_166_136_261, |hash, &byte| {
        (hash ^ u32::from(byte)).wrapping_mul(16_777_619)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_exact_names_with_full_check_after_hash_match() {
        let mut index = DirIndex::new();
        assert!(index.insert(b"a", 3));
        assert!(index.insert(b"ab", 4));
        assert!(index.insert(b"a", 5));
        assert_eq!(index.find(b"a"), Some(5));
        assert_eq!(index.find(b"ab"), Some(4));
        assert_eq!(index.find(b"abc"), None);
        index.used = NAME_BYTES;
        assert!(!index.insert(b"overflow", 6));
        assert_eq!(index.find(b"overflow"), None);
    }
}

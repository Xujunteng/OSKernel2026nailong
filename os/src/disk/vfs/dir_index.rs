// SPDX-License-Identifier: GPL-3.0-only
//! Index one checked, immutable EXT4 directory during a suite case.
use super::{Ext4, ReadAt, Result, errno};

const SLOTS: usize = 4096;
const NAME_BYTES: usize = 128 * 1024;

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
}

impl DirIndex {
    pub(super) const fn new() -> Self {
        Self {
            directory: None,
            complete: false,
            names: [0; NAME_BYTES],
            used: 0,
            entries: [Entry::EMPTY; SLOTS],
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.directory = None;
    }

    /// Some(None) means the complete checked directory has no matching name.
    /// None requests the original checked linear walk if the cache is too small.
    pub(super) fn lookup<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        directory: u32,
        name: &[u8],
    ) -> Result<Option<Option<u32>>> {
        if self.directory != Some(directory) {
            self.directory = None;
            self.entries.fill(Entry::EMPTY);
            self.used = 0;
            let end = fs
                .read_directory(directory, 0, |entry| self.insert(entry.name, entry.inode))
                .map_err(errno)?;
            self.complete = end == fs.metadata(directory).map_err(errno)?.size;
            self.directory = Some(directory);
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

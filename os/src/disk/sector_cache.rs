// SPDX-License-Identifier: GPL-3.0-only
//! A bounded sector cache for VirtIO block devices.

pub(super) const SECTOR_BYTES: usize = 512;
pub(super) const BLOCK_BYTES: usize = 4096;
pub(super) const FLUSH_FEATURE: u32 = 1 << 9;
pub(super) const READ: u32 = 0;
pub(super) const WRITE: u32 = 1;
pub(super) const FLUSH: u32 = 4;
const SLOTS: usize = 16;

#[derive(Clone, Copy)]
struct Slot {
    sector: Option<u64>,
    bytes: [u8; SECTOR_BYTES],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_full_sector_identity_before_reusing_bytes() {
        let mut cache = SectorCache::new();
        assert!(cache.get(0).is_none());
        cache.insert(0, [1; SECTOR_BYTES]);
        cache.insert(1, [2; SECTOR_BYTES]);
        assert_eq!(cache.get(0), Some(&[1; SECTOR_BYTES]));
        let collision = SLOTS as u64;
        cache.insert(collision, [3; SECTOR_BYTES]);
        assert!(cache.get(0).is_none());
        assert_eq!(cache.get(1), Some(&[2; SECTOR_BYTES]));
        assert_eq!(cache.get(collision), Some(&[3; SECTOR_BYTES]));
    }

    #[test]
    fn cached_block_requires_every_sector_and_respects_writes() {
        let mut cache = SectorCache::new();
        let mut source = [0; BLOCK_BYTES];
        for (index, bytes) in source
            .as_chunks_mut::<SECTOR_BYTES>()
            .0
            .iter_mut()
            .enumerate()
        {
            bytes.fill(index as u8 + 1);
        }
        let mut output = [0; BLOCK_BYTES];
        cache.insert_block(11, &source);
        assert!(cache.copy_block(11, &mut output));
        assert_eq!(output, source);
        cache.invalidate(16);
        assert!(!cache.copy_block(11, &mut output));
        cache.insert(16, [42; SECTOR_BYTES]);
        assert!(cache.copy_block(11, &mut output));
        assert_eq!(
            output[5 * SECTOR_BYTES..6 * SECTOR_BYTES],
            [42; SECTOR_BYTES]
        );
    }
}

pub(super) struct SectorCache([Slot; SLOTS]);

impl SectorCache {
    pub(super) const fn new() -> Self {
        Self(
            [Slot {
                sector: None,
                bytes: [0; SECTOR_BYTES],
            }; SLOTS],
        )
    }

    pub(super) fn get(&self, sector: u64) -> Option<&[u8; SECTOR_BYTES]> {
        let slot = &self.0[sector as usize % SLOTS];
        (slot.sector == Some(sector)).then_some(&slot.bytes)
    }

    pub(super) fn invalidate(&mut self, sector: u64) {
        let slot = &mut self.0[sector as usize % SLOTS];
        if slot.sector == Some(sector) {
            slot.sector = None;
        }
    }

    pub(super) fn insert(&mut self, sector: u64, bytes: [u8; SECTOR_BYTES]) {
        self.0[sector as usize % SLOTS] = Slot {
            sector: Some(sector),
            bytes,
        };
    }

    pub(super) fn copy_block(&self, first: u64, out: &mut [u8; BLOCK_BYTES]) -> bool {
        for (index, sector) in out.as_chunks_mut::<SECTOR_BYTES>().0.iter_mut().enumerate() {
            let Some(bytes) = self.get(first + index as u64) else {
                return false;
            };
            *sector = *bytes;
        }
        true
    }

    pub(super) fn insert_block(&mut self, first: u64, data: &[u8; BLOCK_BYTES]) {
        for (index, &sector) in data.as_chunks::<SECTOR_BYTES>().0.iter().enumerate() {
            self.insert(first + index as u64, sector);
        }
    }
}

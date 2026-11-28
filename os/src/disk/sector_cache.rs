// SPDX-License-Identifier: GPL-3.0-only
//! A bounded sector cache for VirtIO block devices.

pub(super) const SECTOR_BYTES: usize = 512;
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
}

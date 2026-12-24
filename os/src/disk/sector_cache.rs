// SPDX-License-Identifier: GPL-3.0-only
//! A bounded sector cache and transfer sizing shared by RV and LA VirtIO block drivers.

pub(super) const SECTOR_BYTES: usize = 512;
pub(super) const BLOCK_BYTES: usize = 4096;
pub(super) const SECTORS_PER_BLOCK: usize = BLOCK_BYTES / SECTOR_BYTES;
/// Maximum contiguous VirtIO data transfer (64 KiB = 16 blocks = 128 sectors).
pub(super) const MAX_TRANSFER_BLOCKS: usize = 16;
pub(super) const MAX_TRANSFER_BYTES: usize = MAX_TRANSFER_BLOCKS * BLOCK_BYTES;
/// Read-ahead window on a block-cache miss (64 KiB = 16 blocks).
pub(super) const READAHEAD_BLOCKS: usize = 16;
pub(super) const FLUSH_FEATURE: u32 = 1 << 9;
pub(super) const READ: u32 = 0;
pub(super) const WRITE: u32 = 1;
pub(super) const FLUSH: u32 = 4;
// 256 sectors = 128 KiB = 32 filesystem blocks (two full read-ahead windows).
const SLOTS: usize = 256;

#[derive(Clone, Copy)]
pub(super) struct Slot {
    sector: Option<u64>,
    bytes: [u8; SECTOR_BYTES],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_drop_evicts_all_sector_tags_and_allows_refill() {
        let mut cache = SectorStore::<4>::new();
        cache.insert(8, [3; SECTOR_BYTES]);
        cache.insert(11, [4; SECTOR_BYTES]);
        cache.discard_clean();
        assert!(cache.get(8).is_none());
        assert!(cache.get(11).is_none());
        cache.insert(11, [9; SECTOR_BYTES]);
        assert_eq!(cache.get(11).unwrap()[0], 9);
    }

    #[test]
    fn differently_sized_devices_keep_independent_tags_and_data() {
        let mut large = SectorStore::<{ 2 * SLOTS }>::new();
        let mut small = SectorCache::new();
        let primary: &mut SectorView = &mut large;
        let auxiliary: &mut SectorView = &mut small;
        for device in [&mut *primary, &mut *auxiliary] {
            device.insert(0, [1; SECTOR_BYTES]);
            device.insert(SLOTS as u64, [2; SECTOR_BYTES]);
        }
        assert!(auxiliary.get(0).is_none());
        assert_eq!(primary.get(0), Some(&[1; SECTOR_BYTES]));
        auxiliary.invalidate(SLOTS as u64);
        assert_eq!(primary.get(SLOTS as u64), Some(&[2; SECTOR_BYTES]));
        assert!(auxiliary.get(SLOTS as u64).is_none());
    }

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

    #[test]
    fn multi_block_cache_roundtrip_and_partial_invalidation() {
        let mut cache = SectorCache::new();
        let mut data = [0u8; 4 * BLOCK_BYTES];
        for (i, chunk) in data.chunks_mut(SECTOR_BYTES).enumerate() {
            chunk.fill((i as u8).wrapping_add(7));
        }
        cache.insert_sectors(64, &data);
        let mut out = [0u8; 4 * BLOCK_BYTES];
        assert!(cache.copy_sectors(64, &mut out));
        assert_eq!(out, data);
        cache.invalidate(64 + 17);
        assert!(!cache.copy_sectors(64, &mut out));
        let mut block0 = [0u8; BLOCK_BYTES];
        assert!(cache.copy_block(64, &mut block0));
        assert_eq!(block0, data[..BLOCK_BYTES]);
    }
}

// Array storage coerces to a slice view without moving cache data or
// allocating on the boot stack. RV and the auxiliary disk keep 128 KiB.
pub(super) struct Cache<T: ?Sized>(T);
pub(super) type SectorStore<const N: usize> = Cache<[Slot; N]>;
pub(super) type SectorCache = SectorStore<SLOTS>;
#[cfg(any(test, target_arch = "loongarch64"))]
pub(super) type SectorView = Cache<[Slot]>;

impl<const N: usize> SectorStore<N> {
    pub(super) const fn new() -> Self {
        Self(
            [Slot {
                sector: None,
                bytes: [0; SECTOR_BYTES],
            }; N],
        )
    }
}

impl<T: AsRef<[Slot]> + AsMut<[Slot]> + ?Sized> Cache<T> {
    /// 槽位由扇区号映射而来，发生冲突时只比较槽号会读到别的扇区。
    /// 命中必须匹配完整标签，同号扇区的设备隔离由各自的缓存实例保证。
    pub(super) fn get(&self, sector: u64) -> Option<&[u8; SECTOR_BYTES]> {
        let slots = self.0.as_ref();
        let slot = &slots[sector as usize % slots.len()];
        (slot.sector == Some(sector)).then_some(&slot.bytes)
    }

    pub(super) fn discard_clean(&mut self) {
        // Writes already invalidate their sector before submitting I/O.
        // These are clean read-through copies, never dirty writeback data.
        for slot in self.0.as_mut() {
            slot.sector = None;
        }
    }

    // 槽号仅由扇区号取模得到。只有完整标签也相等时才能失效，
    // 否则一次延迟的失效请求会误删替换进来的扇区。
    pub(super) fn invalidate(&mut self, sector: u64) {
        // 介质更新后，旧扇区副本不能再命中，否则后续读取会看到写入前的数据。
        let slots = self.0.as_mut();
        let slot = &mut slots[sector as usize % slots.len()];
        if slot.sector == Some(sector) {
            slot.sector = None;
        }
    }

    pub(super) fn insert(&mut self, sector: u64, bytes: [u8; SECTOR_BYTES]) {
        let slots = self.0.as_mut();
        slots[sector as usize % slots.len()] = Slot {
            sector: Some(sector),
            bytes,
        };
    }

    #[allow(dead_code)] // Used by host unit tests and single-block callers.
    pub(super) fn copy_block(&self, first: u64, out: &mut [u8; BLOCK_BYTES]) -> bool {
        self.copy_sectors(first, out)
    }

    #[allow(dead_code)] // Used by host unit tests and single-block callers.
    pub(super) fn insert_block(&mut self, first: u64, data: &[u8; BLOCK_BYTES]) {
        self.insert_sectors(first, data);
    }

    /// 按扇区依次复制。返回 false 时，输出前缀可能已经写入，
    /// 调用者必须重新取得完整请求，不能把前缀当作一次成功的短读。
    pub(super) fn copy_sectors(&self, first: u64, out: &mut [u8]) -> bool {
        debug_assert!(out.len().is_multiple_of(SECTOR_BYTES));
        let (sectors, _) = out.as_chunks_mut::<SECTOR_BYTES>();
        for (index, sector) in sectors.iter_mut().enumerate() {
            let Some(bytes) = self.get(first + index as u64) else {
                return false;
            };
            *sector = *bytes;
        }
        true
    }

    pub(super) fn insert_sectors(&mut self, first: u64, data: &[u8]) {
        debug_assert!(data.len().is_multiple_of(SECTOR_BYTES));
        let (sectors, _) = data.as_chunks::<SECTOR_BYTES>();
        for (index, &sector) in sectors.iter().enumerate() {
            self.insert(first + index as u64, sector);
        }
    }
}

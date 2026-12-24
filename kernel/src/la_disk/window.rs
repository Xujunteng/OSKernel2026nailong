// SPDX-License-Identifier: GPL-3.0-only
//! 单块按需读可能在同一段文件内来回跳转。按完整窗口聚合，避免反复取回重叠扇区。
use super::sector_cache::{
    BLOCK_BYTES, MAX_TRANSFER_BYTES, READAHEAD_BLOCKS, SECTOR_BYTES, SECTORS_PER_BLOCK, SectorView,
};

const WINDOW: u64 = (READAHEAD_BLOCKS * SECTORS_PER_BLOCK) as u64;
const _: () = assert!(READAHEAD_BLOCKS > 0 && READAHEAD_BLOCKS * BLOCK_BYTES <= MAX_TRANSFER_BYTES);

pub(super) struct Window {
    pub first: u64,
    pub bytes: usize,
    skip: usize,
}

impl Window {
    /// 只返回请求区间，缓存中的扇区号始终对应实际传输起点。
    pub(super) fn finish(&self, fetched: &[u8], dst: &mut [u8], cache: &mut SectorView) {
        dst.copy_from_slice(&fetched[self.skip..self.skip + dst.len()]);
        cache.insert_sectors(self.first, fetched);
    }
}

/// 仅对齐的单块请求可以回退到完整窗口的起点。返回值 first 以扇区为单位，
/// skip 是从读回缓冲区起点到原请求位置的字节数，设备尾部不足一窗时不回退。
/// 上层已检查请求不越过盘尾，且长度是整块、非零、不超过 DMA 缓冲区。
/// 多块顺序 I/O、非块对齐和盘尾不完整的窗口继续从请求扇区读起。
pub(super) fn plan(sector: u64, len: usize, sectors: u64) -> Window {
    let start = sector - sector % WINDOW;
    let first = if len == BLOCK_BYTES
        && sector.is_multiple_of(SECTORS_PER_BLOCK as u64)
        && sectors.saturating_sub(start) >= WINDOW
    {
        start
    } else {
        sector
    };
    let available = (sectors.saturating_sub(first) / SECTORS_PER_BLOCK as u64) as usize;
    let requested = len / BLOCK_BYTES;
    let blocks = requested
        .max(READAHEAD_BLOCKS)
        .min(available.max(requested));
    Window {
        first,
        bytes: blocks * BLOCK_BYTES,
        skip: (sector - first) as usize * SECTOR_BYTES,
    }
}

#[cfg(test)]
mod tests {
    use super::super::sector_cache::SectorCache;
    use super::*;

    #[test]
    fn only_full_aligned_single_block_reads_can_move_back() {
        for limit in [WINDOW - 1, WINDOW, 2 * WINDOW + 11, u64::MAX] {
            for sector in limit.saturating_sub(3 * WINDOW)..limit {
                for len in (BLOCK_BYTES..=MAX_TRANSFER_BYTES).step_by(BLOCK_BYTES) {
                    if (len / SECTOR_BYTES) as u64 > limit - sector {
                        break;
                    }
                    let w = plan(sector, len, limit);
                    assert!(w.first <= sector);
                    assert!(w.bytes <= MAX_TRANSFER_BYTES && w.skip + len <= w.bytes);
                    assert!((w.bytes / SECTOR_BYTES) as u64 <= limit - w.first);
                    assert_eq!(w.skip, (sector - w.first) as usize * SECTOR_BYTES);
                    if len == BLOCK_BYTES
                        && sector.is_multiple_of(SECTORS_PER_BLOCK as u64)
                        && sector / WINDOW < limit / WINDOW
                    {
                        assert_eq!(w.first, sector / WINDOW * WINDOW);
                        assert_eq!(w.bytes, READAHEAD_BLOCKS * BLOCK_BYTES);
                    } else {
                        assert_eq!(w.first, sector);
                        let available = (limit - sector) as usize / SECTORS_PER_BLOCK;
                        assert_eq!(
                            w.bytes,
                            available.min(READAHEAD_BLOCKS.max(len / BLOCK_BYTES)) * BLOCK_BYTES
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn reverse_reads_reuse_the_same_bytes_and_respect_invalidations() {
        let mut cache = SectorCache::new();
        let mut data: Vec<u8> = (0..2 * READAHEAD_BLOCKS * BLOCK_BYTES)
            .map(|i| (i / SECTOR_BYTES + i % SECTOR_BYTES) as u8)
            .collect();
        let mut reads = 0;
        let mut out = [0; BLOCK_BYTES];
        let mut read = |cache: &mut SectorCache, data: &[u8], sector: u64| {
            let at = sector as usize * SECTOR_BYTES;
            if !cache.copy_sectors(sector, &mut out) {
                let w = plan(sector, BLOCK_BYTES, 2 * WINDOW);
                let start = w.first as usize * SECTOR_BYTES;
                let fetched = &data[start..start + w.bytes];
                w.finish(fetched, &mut out, cache);
                reads += 1;
            }
            assert_eq!(out, data[at..at + BLOCK_BYTES]);
        };
        for i in (0..READAHEAD_BLOCKS).rev() {
            read(&mut cache, &data, WINDOW + (i * SECTORS_PER_BLOCK) as u64);
        }
        let changed = WINDOW + 1;
        data[changed as usize * SECTOR_BYTES] ^= 0xff;
        cache.invalidate(changed);
        read(&mut cache, &data, WINDOW);
        assert_eq!(reads, 2);
    }
}

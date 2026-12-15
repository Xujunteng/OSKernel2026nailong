// SPDX-License-Identifier: GPL-3.0-only
//! Reuse inactive 4 KiB page tables. A bit covers eight adjacent PTEs.
//! Small address spaces switch often. Bound bookkeeping to 256 bytes,
//! falling back to a whole-page clear beyond this prefix.

#[derive(Debug)]
pub(crate) struct TableWrites([u64; 32]);

impl TableWrites {
    pub(crate) const fn new() -> Self {
        // The caller may have used the same storage for an earlier address
        // space. No assumption about those entries is safe on first use.
        Self([u64::MAX; 32])
    }

    #[inline]
    pub(crate) fn mark(&mut self, table: usize, entry: usize) {
        if let Some(word) = self.0.get_mut(table) {
            *word |= 1 << (entry / 8);
        }
    }

    #[inline]
    pub(crate) fn reset(&mut self, table: usize, entries: &mut [u64; 512]) {
        let Some(dirty) = self.0.get_mut(table) else {
            entries.fill(0);
            return;
        };
        let mut word = core::mem::take(dirty);
        if word == u64::MAX {
            entries.fill(0);
            return;
        }
        while word != 0 {
            let first = word.trailing_zeros() as usize * 8;
            entries[first..first + 8].fill(0);
            word &= word - 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuse_zeros_every_previously_published_entry_including_boundaries() {
        let mut writes = TableWrites::new();
        for table in [0, 1, 31, 32, 513] {
            let mut entries = [u64::MAX; 512];
            for round in 0..128 {
                writes.reset(table, &mut entries);
                assert!(entries.iter().all(|&pte| pte == 0));
                for i in [0, 7, 8, 15, 16, 503, 504, 511, (round * 37) % 512] {
                    writes.mark(table, i);
                    entries[i] = 13;
                }
            }
        }
    }

    #[test]
    fn unused_tables_keep_their_marks_until_reallocated() {
        let mut writes = TableWrites::new();
        let mut a = [1; 512];
        let mut b = [2; 512];
        writes.reset(0, &mut a);
        writes.reset(1, &mut b);
        writes.mark(1, 511);
        b[511] = 42;
        for i in 0..512 {
            writes.mark(0, i);
            a[i] = 13;
        }
        writes.reset(0, &mut a);
        assert_eq!(b[511], 42);
        writes.reset(1, &mut b);
        assert_eq!(a, [0; 512]);
        assert_eq!(b, a);
    }
}

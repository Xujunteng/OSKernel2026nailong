// SPDX-License-Identifier: GPL-3.0-only
//! 单核进程切换时的备用页表索引。只记录暂停的地址空间，不持有用户页引用。

const EMPTY: u16 = u16::MAX;

pub(crate) struct RootCache<const VMS: usize, const SLOTS: usize> {
    owner: [u16; SLOTS],
    // 提示值可能过期。只有槽位反向记录的 VM 也匹配，才允许恢复旧页表。
    hint: [u8; VMS],
    capacity: usize,
    next: usize,
}

impl<const VMS: usize, const SLOTS: usize> RootCache<VMS, SLOTS> {
    pub(crate) fn new(capacity: usize) -> Self {
        const { assert!(VMS <= u16::MAX as usize && SLOTS <= u8::MAX as usize + 1) };
        assert!(capacity > 0 && capacity <= SLOTS);
        Self {
            owner: [EMPTY; SLOTS],
            hint: [0; VMS],
            capacity,
            next: 0,
        }
    }

    fn find(&self, vm: usize) -> Option<usize> {
        let slot = self.hint[vm] as usize;
        (usize::from(self.owner[slot]) == vm).then_some(slot)
    }

    pub(crate) fn invalidate(&mut self, vm: usize) {
        if let Some(slot) = self.find(vm) {
            self.owner[slot] = EMPTY;
        }
    }

    pub(crate) fn clear(&mut self) {
        self.owner.fill(EMPTY);
    }

    /// 先取出目标根，再把旧根放进交换槽。命中时保持原有淘汰次序。
    /// 若旧根有待提交的写保护或已退出，不缓存它。双重未命中可就地重建。
    pub(crate) fn exchange(&mut self, old: usize, vm: usize, keep: bool) -> Option<(usize, bool)> {
        let previous = self.find(vm);
        let slot = match previous {
            Some(slot) => slot,
            None if keep => {
                let slot = self.next;
                self.next = if slot + 1 == self.capacity {
                    0
                } else {
                    slot + 1
                };
                slot
            }
            None => return None,
        };
        self.owner[slot] = if keep {
            self.hint[old] = slot as u8;
            old as u16
        } else {
            EMPTY
        };
        Some((slot, previous.is_some()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_hints_never_restore_a_different_owner() {
        let mut c = RootCache::<416, 39>::new(1);
        assert_eq!(c.exchange(415, 0, true), Some((0, false)));
        assert_eq!(c.exchange(0, 1, true), Some((0, false)));
        c.invalidate(415); // The slot is now owned by 0.
        assert_eq!(c.exchange(1, 0, false), Some((0, true)));
        assert_eq!(c.exchange(0, 1, false), None);
        assert_eq!(c.exchange(1, 415, true), Some((0, false)));
        c.clear();
        assert_eq!(c.exchange(415, 1, false), None);
    }

    #[test]
    fn matches_linear_lookup_on_switch_reuse_and_eviction() {
        const VMS: usize = 416;
        const SLOTS: usize = 39;
        for capacity in [1, 7, 8, 23, SLOTS] {
            let mut c = RootCache::<VMS, SLOTS>::new(capacity);
            let mut linear = vec![None; capacity];
            let (mut active, mut next) = (0, 0);
            let mut rng = 67usize;
            for step in 0..8000 {
                rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                // A working set that fits, one more than capacity, and a burst.
                let size = [capacity + 1, capacity + 2, VMS][(step / 100) % 3];
                let mut vm = (rng >> 9) % size;
                if active == vm {
                    vm = (vm + 1) % size;
                }
                if step % 509 == 0 {
                    c.clear();
                    linear.fill(None);
                } else if step % 13 == 0 {
                    c.invalidate(vm);
                    for owner in &mut linear {
                        if *owner == Some(vm) {
                            *owner = None;
                        }
                    }
                }
                let keep = step % 7 != 0;
                let old = linear.iter().position(|&id| id == Some(vm));
                let expected = if keep || old.is_some() {
                    let bank = old.unwrap_or_else(|| {
                        let index = next;
                        next = (next + 1) % capacity;
                        index
                    });
                    linear[bank] = keep.then_some(active);
                    Some((bank, old.is_some()))
                } else {
                    None
                };
                assert_eq!(c.exchange(active, vm, keep), expected);
                for (slot, owner) in linear.iter().enumerate() {
                    if let Some(id) = *owner {
                        assert_eq!(c.find(id), Some(slot));
                    }
                }
                assert_eq!(c.find(vm), None);
                active = vm;
            }
        }
    }
}

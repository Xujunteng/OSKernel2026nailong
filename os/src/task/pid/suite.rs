// SPDX-License-Identifier: GPL-3.0-only
//! Cyclic Linux IDs with compact, independently reusable mapping slots.

#[cfg(test)]
extern crate alloc;
use alloc::vec::Vec;

pub(crate) struct Pool<const LIMIT: usize> {
    next: usize,
    // One entry per outstanding identity at peak, including IDs pinned only
    // by a process group, session or waiter. Zero marks a reusable slot.
    slots: Vec<usize>,
}

impl<const LIMIT: usize> Pool<LIMIT> {
    pub(crate) fn new() -> Self {
        assert!(LIMIT > 1);
        Self {
            next: 1,
            slots: Vec::new(),
        }
    }

    pub(crate) fn alloc(&mut self) -> Option<(usize, usize)> {
        // At most slots.len() candidates can be held, even at wraparound.
        let pid = (self.next..LIMIT)
            .chain(1..self.next)
            .find(|id| !self.slots.contains(id))?;
        let index = match self.slots.iter().position(|&id| id == 0) {
            Some(index) => index,
            None => {
                self.slots.try_reserve(1).ok()?;
                self.slots.push(0);
                self.slots.len() - 1
            }
        };
        self.slots[index] = pid;
        self.next = if pid + 1 == LIMIT { 1 } else { pid + 1 };
        // Slot zero would overlap the leader's fixed trap context.
        Some((pid, index + 1))
    }

    pub(crate) fn release(&mut self, pid: usize, slot: usize) {
        let entry = &mut self.slots[slot - 1];
        assert!(pid != 0 && *entry == pid, "stale PID mapping slot");
        *entry = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::Pool;

    #[test]
    fn churn_reuses_mappings_without_repeating_ids() {
        let mut pool = Pool::<{ 1 << 22 }>::new();
        assert_eq!(pool.alloc(), Some((1, 1)));
        for expected in 2..=100_000 {
            let (pid, slot) = pool.alloc().unwrap();
            assert_eq!((pid, slot), (expected, 2));
            pool.release(pid, slot);
        }
        assert_eq!(pool.slots.len(), 2);
    }

    #[test]
    fn wrap_skips_held_ids_and_exhaustion_recovers() {
        let mut pool = Pool::<6>::new();
        let supervisor = pool.alloc().unwrap();
        let group = pool.alloc().unwrap();
        let worker = pool.alloc().unwrap();
        let zombie = pool.alloc().unwrap();
        pool.release(worker.0, worker.1);
        assert_eq!(pool.alloc(), Some((5, worker.1)));
        pool.release(5, worker.1);
        assert_eq!(pool.alloc(), Some(worker));
        assert_eq!(pool.alloc(), Some((5, 5)));
        assert_eq!(pool.alloc(), None);
        pool.release(group.0, group.1);
        assert_eq!(pool.alloc(), Some(group));
        assert_eq!(pool.alloc(), None);
        assert_eq!((supervisor.0, zombie.0), (1, 4));
    }

    #[test]
    fn slots_cover_the_supervisor_and_a_full_task_table() {
        let mut pool = Pool::<{ 1 << 22 }>::new();
        for id in 1..=513 {
            assert_eq!(pool.alloc(), Some((id, id)));
        }
        pool.release(257, 257);
        assert_eq!(pool.alloc(), Some((514, 257)));
        assert_eq!(pool.slots.len(), 513);
    }

    #[test]
    #[should_panic(expected = "stale PID mapping slot")]
    fn stale_release_cannot_free_a_new_owner() {
        let mut pool = Pool::<8>::new();
        let (old, slot) = pool.alloc().unwrap();
        pool.release(old, slot);
        assert_eq!(pool.alloc(), Some((2, slot)));
        pool.release(old, slot);
    }
}

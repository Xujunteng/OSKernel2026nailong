// SPDX-License-Identifier: GPL-3.0-only
//! Round-robin order across LoongArch real-time windows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DispatchQueue {
    GlobalOrdinary,
    LocalOrdinary { fifo_pid: usize },
    Other,
}

pub(crate) struct Turns {
    pub(crate) queue: DispatchQueue,
    last_global: usize,
    local: Option<(usize, u64, usize)>,
}

impl Turns {
    pub(crate) fn new() -> Self {
        Self {
            queue: DispatchQueue::GlobalOrdinary,
            last_global: 0,
            local: None,
        }
    }

    /// Selection alone is provisional. Installing the image may already
    /// consume the remaining ordinary window before we can enter PLV3.
    pub(crate) fn entered(&mut self, slot: usize, end: u64) {
        self.local = match self.queue {
            DispatchQueue::LocalOrdinary { fifo_pid } => Some((fifo_pid, end, slot)),
            _ => None,
        };
        if self.queue == DispatchQueue::GlobalOrdinary {
            self.last_global = slot;
        }
    }

    /// A late timer or remap may consume the entire global half of an
    /// ordinary window. Carry one attempt, never a backlog or a delay for
    /// a newly eligible FIFO thread. Any non-local entry consumes it.
    pub(crate) fn missed_global(&self, pid: usize, now: u64, period: u64) -> bool {
        self.local.is_some_and(|(owner, end, _)| {
            owner == pid && now.checked_sub(end).is_some_and(|age| age < period)
        })
    }

    pub(crate) fn choose_global(&self, mut ready: impl Iterator<Item = usize>) -> Option<usize> {
        // The last local worker has already had CPU. Do not give it
        // the global half as well if another ordinary task is waiting.
        let first = ready.next()?;
        // After switching to global but before entering PLV3 the local
        // marker still exists. This scan is for a preempting peer. Skipping
        // that peer again could leave the new task without a time slice.
        if self.queue != DispatchQueue::GlobalOrdinary
            && self.local.is_some_and(|(_, _, served)| served == first)
        {
            return ready.next().or(Some(first));
        }
        Some(first)
    }

    /// While selected, still scan after the active task so that a ready
    /// peer can arm the ordinary time slice, even on the first dispatch.
    pub(crate) fn first(&self, active: usize) -> usize {
        let cursor = if self.queue == DispatchQueue::GlobalOrdinary {
            active
        } else {
            self.last_global
        };
        cursor + 1
    }
}

/// Bound the quantum adjustment. Never change a FIFO window or shorten
/// the only runnable family's turns. Thread slots do not count as forks.
pub(crate) fn family_divisor(
    parent: usize,
    (mut peers, mut other): (u64, bool),
    ready: impl Iterator<Item = (usize, bool, bool)>,
) -> u64 {
    for (ppid, realtime, process) in ready {
        if realtime {
            return 1;
        }
        if process {
            if ppid == parent {
                peers += 1;
            } else {
                other = true;
            }
        }
    }
    if other && peers >= 8 {
        peers.min(16)
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::{DispatchQueue::*, Turns};

    #[test]
    fn fork_burst_shares_a_turn_only_across_competing_ordinary_families() {
        let fork = (7, false, true);
        let other = (3, false, true);
        let family = |n| core::iter::repeat_n(fork, n);
        let share = |n| super::family_divisor(7, (0, false), family(n).chain([other]));
        assert_eq!(share(7), 1);
        assert_eq!(share(8), 8);
        assert_eq!(super::family_divisor(7, (7, true), family(1)), 8);
        assert_eq!(
            super::family_divisor(7, (16, false), [other].into_iter()),
            16
        );
        assert_eq!(
            super::family_divisor(7, (16, true), [(7, true, false)].into_iter()),
            1
        );
        assert_eq!(share(80), 16);
        assert_eq!(super::family_divisor(7, (0, false), family(16)), 1);
        assert_eq!(
            super::family_divisor(7, (0, false), family(16).chain([other, (3, true, false)])),
            1
        );
        assert_eq!(
            super::family_divisor(7, (0, false), family(7).chain([other, (7, false, false)])),
            1
        );
    }

    #[test]
    fn lost_window_preserves_the_unserved_turn() {
        let mut turns = Turns::new();
        turns.entered(0, 20);
        turns.queue = GlobalOrdinary;
        assert_eq!(turns.first(1), 2); // Still see the next peer for preemption.
        // Remapping took the rest of this window. Slot 1 never entered PLV3.
        turns.queue = Other;
        turns.entered(3, 20);
        turns.queue = LocalOrdinary { fifo_pid: 10 };
        turns.entered(4, 20);
        assert_eq!(turns.first(4), 1);
    }

    #[test]
    fn each_actual_global_turn_advances_once() {
        let mut turns = Turns::new();
        for slot in [1, 2, 4, 1] {
            turns.queue = GlobalOrdinary;
            turns.entered(slot, 20);
            turns.entered(slot, 20);
            turns.queue = Other;
            turns.entered(3, 20);
            assert_eq!(turns.first(3), slot + 1);
        }
    }

    #[test]
    fn only_the_immediately_missed_global_turn_can_carry() {
        let mut turns = Turns::new();
        turns.queue = LocalOrdinary { fifo_pid: 10 };
        turns.entered(4, 20);
        assert!(!turns.missed_global(10, 19, 20));
        assert!(!turns.missed_global(11, 20, 20));
        assert!(!turns.missed_global(10, 40, 20));
        assert!(turns.missed_global(10, 20, 20));
        turns.queue = GlobalOrdinary;
        assert!(turns.missed_global(10, 21, 20)); // remap alone is not progress
        turns.entered(1, 40);
        assert!(!turns.missed_global(10, 22, 20));
        turns.queue = LocalOrdinary { fifo_pid: 10 };
        turns.entered(4, 40);
        turns.queue = Other;
        turns.entered(3, 60);
        assert!(!turns.missed_global(10, 42, 20));
    }

    #[test]
    fn local_service_cannot_take_both_halves_while_a_peer_waits() {
        let mut turns = Turns::new();
        turns.queue = LocalOrdinary { fifo_pid: 10 };
        turns.entered(4, 20);
        assert_eq!(turns.choose_global([4, 1, 2].into_iter()), Some(1));
        assert_eq!(turns.choose_global([2, 4, 1].into_iter()), Some(2));
        assert_eq!(turns.choose_global([4].into_iter()), Some(4));
        assert_eq!(turns.choose_global([].into_iter()), None);
        turns.queue = GlobalOrdinary;
        // A demoted FIFO leader is active and the only other runnable
        // worker just had the last local turn. Still arm the time slice.
        assert_eq!(turns.choose_global([4, 1].into_iter()), Some(4));
        turns.entered(1, 20);
        assert_eq!(turns.choose_global([4, 2].into_iter()), Some(4));
    }
}

// SPDX-License-Identifier: GPL-3.0-only
//! Skip stable ordinary tasks and private local I/O waits. The task remains
//! authoritative. A change in endpoint readiness or a signal discards the
//! index before dispatch. Membership never hides a task from process APIs.

use core::ops::Range;

#[derive(Clone, Copy)]
pub(crate) struct Parked<const N: usize> {
    masks: [u64; N],
    readers_only: bool,
    reader_queues: u64,
    ordinary: [u64; N],
    // Subsets of ordinary. Account for a burst of forked leaders without
    // loading every Task on every switch. Thread slots are never leaders.
    leaders: [u64; N],
    siblings: [u64; N],
    family: usize,
    indefinite: bool,
    generation: u64,
}

impl<const N: usize> Default for Parked<N> {
    fn default() -> Self {
        Self {
            masks: [0; N],
            readers_only: true,
            reader_queues: 0,
            ordinary: [0; N],
            leaders: [0; N],
            siblings: [0; N],
            family: 0,
            indefinite: false,
            generation: 0,
        }
    }
}

impl<const N: usize> Parked<N> {
    pub(crate) fn sleep(&mut self, slot: usize, indefinite: bool) {
        self.readers_only = false;
        self.indefinite |= indefinite;
        self.masks[slot / 64] |= 1 << (slot % 64);
    }

    pub(crate) fn local_sleep(&mut self, slot: usize, queue: Option<u16>) {
        if let Some(q) = queue {
            self.reader_queues |= 1 << (q % 64);
        } else {
            self.readers_only = false;
        }
        self.masks[slot / 64] |= 1 << (slot % 64);
    }

    pub(crate) fn only_readers(&self) -> bool {
        self.readers_only
    }

    // 被动读端不会因读取消耗而就绪。队列仅保留低六位，碰撞只会使
    // 写操作提前返回外层，由完整 fd 等待逻辑复查，绝不吞掉唤醒。
    pub(crate) fn watches(&self, queue: usize) -> bool {
        self.reader_queues & (1 << (queue % 64)) != 0
    }

    /// 只确认本批次已经完成、且不可能唤醒任何缓存读端的那一次传输。
    /// fd 关闭、无法识别的队列、跨代变化一律留给下一次完整唤醒检查。
    pub(crate) fn transferred(&mut self, (generation, queue): (u64, Option<u16>), write: bool) {
        if let Some(q) = queue
            && self.readers_only
            && generation == self.generation.wrapping_add(1)
            && (!write || !self.watches(usize::from(q)))
        {
            self.generation = generation;
        }
    }

    pub(crate) fn clear(&mut self) {
        self.unpark();
        self.reset_ordinary();
    }

    fn reset_ordinary(&mut self) {
        self.ordinary.fill(0);
        self.leaders.fill(0);
        self.siblings.fill(0);
    }

    pub(crate) fn forget_ordinary(&mut self, slot: usize) {
        let keep = !(1 << (slot % 64));
        self.ordinary[slot / 64] &= keep;
        self.leaders[slot / 64] &= keep;
        self.siblings[slot / 64] &= keep;
    }

    pub(crate) fn ordinary(&mut self, slot: usize) {
        self.ordinary[slot / 64] |= 1 << (slot % 64);
    }

    pub(crate) fn leader(&mut self, slot: usize, parent: usize) {
        self.ordinary(slot);
        self.leaders[slot / 64] |= 1 << (slot % 64);
        if self.family == parent {
            self.siblings[slot / 64] |= 1 << (slot % 64);
        }
    }

    /// The caller still checks all dynamic events, including FIFO and
    /// signal wakeups. A different large family takes the full scan. Once
    /// the current family is small, change focus by dropping the summary.
    pub(crate) fn known_family(&mut self, parent: usize) -> Option<(u64, bool)> {
        let peers = self
            .siblings
            .iter()
            .map(|bits| u64::from(bits.count_ones()))
            .sum();
        if self.family == parent {
            return Some((peers, self.leaders != self.siblings));
        }
        if peers >= 8 {
            return None;
        }
        self.reset_ordinary();
        self.family = parent;
        Some((0, false))
    }

    fn unpark(&mut self) {
        self.indefinite = false;
        self.readers_only = true;
        self.reader_queues = 0;
        self.masks.fill(0);
    }

    pub(crate) fn observe(
        &mut self,
        (generation, transfer): (u64, Option<u16>),
        readers: &[Option<u16>],
    ) {
        if generation == self.generation {
            return;
        }
        // 只有能指明单一队列的变化，才有依据跳过等待其他队列的读者。
        // 来源不明的等待也要重查，避免把一次可能的唤醒过滤掉。
        if let Some(queue) = transfer
            && generation == self.generation.wrapping_add(1)
        {
            // Only a private anonymous reader on a *different* pinned
            // queue can stay parked across this single transition.
            self.indefinite = false;
            if self.readers_only && !self.watches(usize::from(queue)) {
                self.generation = generation;
                return;
            }
            self.readers_only = true;
            self.reader_queues = 0;
            for (i, word) in self.masks.iter_mut().enumerate() {
                let mut pending = *word;
                while pending != 0 {
                    let bit = pending.trailing_zeros() as usize;
                    if let Some(q) = readers[i * 64 + bit]
                        && q != queue
                    {
                        self.reader_queues |= 1 << (q % 64);
                    } else {
                        *word &= !(1 << bit);
                    }
                    pending &= pending - 1;
                }
            }
        } else {
            self.unpark();
        }
        self.generation = generation;
    }

    pub(crate) fn indefinite(&self) -> bool {
        self.indefinite
    }

    pub(crate) fn events(
        &self,
        end: usize,
        threads: Range<usize>,
    ) -> impl Iterator<Item = usize> + use<N> {
        self.eligible(end, threads, true, 0)
    }

    pub(crate) fn candidates(
        &self,
        end: usize,
        threads: Range<usize>,
    ) -> impl Iterator<Item = usize> + use<N> {
        self.eligible(end, threads, false, 0)
    }

    pub(crate) fn rotated(
        &self,
        end: usize,
        threads: Range<usize>,
        first: usize,
    ) -> impl Iterator<Item = usize> + use<N> {
        self.eligible(end, threads, false, first)
    }

    // Snapshot the same live set as scan(). When both disjoint ranges
    // fit in one word, remove only their gap before rotating the bits.
    // The iterator restores the original slot numbers on each yield.
    #[inline(always)]
    fn eligible(
        &self,
        end: usize,
        threads: Range<usize>,
        events: bool,
        first: usize,
    ) -> Eligible<N> {
        if N != 0 && end <= 64 {
            let below = |n: usize| 1u64.checked_shl(n as u32).unwrap_or(0).wrapping_sub(1);
            let allowed = |i: usize| !(self.masks[i] | if events { self.ordinary[i] } else { 0 });
            let mut mask = below(end) & allowed(0);
            let start = first.min(end);
            // Borrowed slots below end are already present exactly once.
            // Compact the unused hole before the remaining worker range.
            let from = threads.start.max(end);
            let n = threads.end.saturating_sub(from);
            if n == 0 {
                return Eligible::One(mask.rotate_right(start as u32), start, 64, 0);
            }
            // 进程与工作线程之间可能留有空槽。把两段压进一个字时连同游标一起
            // 平移，迭代器返回槽号时再补回间隔，以保持跨段的轮转顺序。
            if n <= 64 - end && from / 64 == (threads.end - 1) / 64 {
                let workers = (allowed(from / 64) >> (from % 64)) & below(n);
                mask |= workers << end;
                let cursor = start + first.saturating_sub(from).min(n);
                return Eligible::One(mask.rotate_right(cursor as u32), cursor, end, from - end);
            }
        }
        let mut scan = self.scan(end, threads, events);
        let word = first / 64;
        if first != 0 && word < scan.words {
            let mask = u64::MAX << (first % 64);
            // Start in the middle of this word. Its prefix is visited only
            // on wrap, after every earlier word, including borrowed slots.
            scan.pos = word;
            scan.wrap = Some((word, scan.ready[word] & !mask));
            scan.ready[word] &= mask;
        }
        Eligible::Many(scan)
    }

    // Snapshot just the eligible bits. Slots can be woken while walking the
    // snapshot. A thread borrowing a process slot must appear exactly once.
    fn scan(&self, end: usize, threads: Range<usize>, events: bool) -> Scan<N> {
        let last = if threads.is_empty() {
            end
        } else {
            end.max(threads.end)
        };
        let words = last.div_ceil(64);
        let mut ready = [0; N];
        for (word, dest) in ready[..words].iter_mut().enumerate() {
            let begin = word * 64;
            let below = |limit: usize| -> u64 {
                if limit <= begin {
                    0
                } else {
                    u64::MAX >> (begin + 64).saturating_sub(limit)
                }
            };
            let live = below(end) | (below(threads.end) & !below(threads.start));
            let exclude = self.masks[word] | if events { self.ordinary[word] } else { 0 };
            *dest = live & !exclude;
        }
        Scan {
            current: 0,
            ready,
            pos: 0,
            words,
            wrap: None,
        }
    }
}

enum Eligible<const N: usize> {
    // Rotated mask, cursor in the compact mask, first worker, removed gap.
    One(u64, usize, usize, usize),
    Many(Scan<N>),
}

impl<const N: usize> Iterator for Eligible<N> {
    type Item = usize;
    #[inline(always)]
    fn next(&mut self) -> Option<usize> {
        match self {
            Self::One(0, ..) => None,
            Self::One(bits, start, pivot, gap) => {
                let first = bits.trailing_zeros() as usize;
                *bits &= *bits - 1;
                let at = (first + *start) & 63;
                Some(if at < *pivot { at } else { at + *gap })
            }
            Self::Many(scan) => scan.next(),
        }
    }
}

struct Scan<const N: usize> {
    // The cursor advances when a word is loaded. Drain its remaining
    // bits locally before advancing or wrapping to the starting word.
    current: u64,
    ready: [u64; N],
    pos: usize,
    words: usize,
    wrap: Option<(usize, u64)>,
}

impl<const N: usize> Iterator for Scan<N> {
    type Item = usize;
    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        while self.current == 0 {
            if self.pos >= self.words {
                let (word, bits) = self.wrap.take()?;
                self.ready[word] = bits;
                self.pos = 0;
                self.words = word + 1;
            }
            self.current = self.ready[self.pos];
            self.pos += 1;
        }
        let first = self.current.trailing_zeros() as usize;
        self.current &= self.current - 1;
        Some((self.pos - 1) * 64 + first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrelated_drain_then_write_wakes_all_aliases_but_not_collisions() {
        let mut parked = Parked::<2>::default();
        let mut readers = [None; 68];
        for (slot, q) in [(0, 5), (63, 69), (64, 5), (67, 8)] {
            readers[slot] = Some(q);
            parked.local_sleep(slot, Some(q));
        }
        assert!(parked.only_readers() && parked.watches(5) && parked.watches(133));
        assert!(!parked.watches(4));
        parked.transferred((1, Some(8)), false);
        parked.transferred((2, Some(4)), true);
        parked.transferred((3, Some(5)), true); // Actual writer must go through observe.
        assert_eq!(parked.generation, 2);
        parked.observe((3, Some(5)), &readers);
        assert_eq!(parked.masks, [1 << 63, 1 << 3]);
        assert!(parked.watches(69));
        parked.observe((4, Some(69)), &readers);
        assert_eq!(parked.masks, [0, 1 << 3]);
        assert!(!parked.watches(69));
    }

    #[test]
    fn shared_observer_close_and_skipped_generation_force_recheck() {
        let mut parked = Parked::<1>::default();
        parked.local_sleep(1, None);
        assert!(!parked.only_readers());
        parked.transferred((1, Some(1)), false);
        assert_eq!(parked.generation, 0);
        parked.observe((1, Some(1)), &[None, None]);
        assert_eq!(parked.masks, [0]);
        for change in [(2, None), (4, Some(9))] {
            parked.local_sleep(0, Some(7));
            parked.transferred(change, false);
            assert_ne!(parked.generation, change.0);
            parked.observe(change, &[Some(7)]);
            assert!(!parked.watches(7));
            assert_eq!(parked.masks, [0]);
        }
        parked.sleep(0, true);
        assert!(!parked.only_readers());
        parked.clear();
        assert!(parked.only_readers() && !parked.indefinite());
    }

    #[test]
    fn a_single_transfer_keeps_only_pinned_unrelated_readers_asleep() {
        let mut parked = Parked::<2>::default();
        let mut readers = [None; 66];
        readers[1] = Some(4);
        readers[63] = Some(9);
        readers[64] = Some(4);
        readers[65] = Some(9);
        // Two readers per queue and one multi-purpose indefinite poll.
        for i in [0, 1, 63, 64, 65] {
            parked.sleep(i, i == 0);
        }
        let awake = |p: &Parked<2>| p.candidates(2, 63..66).collect::<Vec<_>>();
        assert_eq!(awake(&parked), []);
        parked.observe((1, Some(9)), &readers);
        assert_eq!(awake(&parked), [0, 63, 65]);
        assert!(!parked.indefinite());
        parked.observe((1, Some(9)), &readers);
        assert_eq!(awake(&parked), [0, 63, 65]);
        parked.observe((2, Some(4)), &readers);
        assert_eq!(awake(&parked), [0, 1, 63, 64, 65]);

        // A close, dup3, two transfers or a new signal require a rescan.
        for change in [(3, None), (5, Some(9))] {
            parked.sleep(1, false);
            parked.observe(change, &readers);
            assert_eq!(awake(&parked), [0, 1, 63, 64, 65]);
        }
        parked.sleep(64, false);
        parked.clear();
        assert_eq!(awake(&parked), [0, 1, 63, 64, 65]);
    }

    #[test]
    fn parked_holes_do_not_hide_threads_or_reused_slots() {
        let mut parked = Parked::<7>::default();
        for slot in 1..399 {
            parked.sleep(slot, true);
        }
        parked.sleep(418, true);
        let remaining = |parked: &Parked<7>| parked.candidates(401, 416..420).collect::<Vec<_>>();
        assert_eq!(remaining(&parked), [0, 399, 400, 416, 417, 419]);
        assert!(parked.indefinite());
        parked.observe((0, None), &[]);
        assert_eq!(remaining(&parked), [0, 399, 400, 416, 417, 419]);
        parked.observe((1, None), &[]);
        assert!(!parked.indefinite());
        assert_eq!(parked.candidates(63, 416..416).count(), 63);
        parked.sleep(1, true);
        parked.clear();
        assert_eq!(
            parked.candidates(2, 416..418).collect::<Vec<_>>(),
            [0, 1, 416, 417]
        );
    }

    #[test]
    fn ordinary_tasks_stay_runnable_but_not_in_event_scans() {
        let mut p = Parked::<2>::default();
        p.ordinary(2);
        p.sleep(3, false);
        assert!(!p.indefinite());
        assert_eq!(p.events(4, 64..65).collect::<Vec<_>>(), [0, 1, 64]);
        assert_eq!(p.candidates(4, 64..65).collect::<Vec<_>>(), [0, 1, 2, 64]);
        p.observe((1, None), &[]);
        assert_eq!(p.events(4, 64..65).collect::<Vec<_>>(), [0, 1, 3, 64]);
        p.forget_ordinary(2);
        assert_eq!(p.events(4, 64..65).count(), 5);
    }

    #[test]
    fn borrowed_process_slots_survive_process_frontier_changes() {
        let mut p = Parked::<8>::default();
        p.sleep(402, false);
        p.ordinary(418);
        for end in [2, 397, 405, 416, 3] {
            let live = (0..end).chain(397.max(end)..424).filter(|&i| i != 402);
            assert_eq!(
                p.candidates(end, 397..424).collect::<Vec<_>>(),
                live.clone().collect::<Vec<_>>()
            );
            assert_eq!(
                p.events(end, 397..424).collect::<Vec<_>>(),
                live.filter(|&i| i != 418).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn accounting_keeps_other_parents_and_threads_out_of_the_sibling_count() {
        let mut p = Parked::<3>::default();
        assert_eq!(p.known_family(7), Some((0, false)));
        for i in 60..78 {
            p.leader(i, 7);
        }
        p.ordinary(80);
        // A thread alone cannot shorten a quantum.
        assert_eq!(p.known_family(7), Some((18, false)));
        p.leader(128, 3);
        assert_eq!(p.known_family(7), Some((18, true)));
        assert_eq!(p.known_family(3), None);
        p.forget_ordinary(128);
        assert_eq!(p.known_family(7), Some((18, false)));
        for i in 60..74 {
            p.forget_ordinary(i);
        }
        assert_eq!(p.known_family(7), Some((4, false)));
        // A new focus must expose every previously cached slot to the
        // event pass before subsequent summaries can omit it.
        assert_eq!(p.known_family(3), Some((0, false)));
        assert_eq!(p.events(130, 130..130).count(), 130);
        p.leader(75, 3);
        assert_eq!(p.known_family(3), Some((1, false)));
        p.clear();
        assert_eq!(p.known_family(3), Some((0, false)));
    }

    #[test]
    fn rotation_scans_each_eligible_slot_exactly_once() {
        let mut parked = Parked::<7>::default();
        for i in (0..440).step_by(5) {
            parked.sleep(i, false);
        }
        for (end, threads) in [
            (0, 440..440),
            (1, 440..440),
            (64, 0..64),
            (61, 63..64),
            (64, 64..128),
            (63, 416..440),
            (0, 416..440),
            (2, 448..448),
            (64, 10..65),
            (127, 416..440),
            (416, 397..424),
            (416, 440..440),
        ] {
            let all = (0..end)
                .chain(threads.start.max(end)..threads.end)
                .filter(|i| i % 5 != 0);
            for start in 0..=441 {
                let expected = all
                    .clone()
                    .filter(|&i| i >= start)
                    .chain(all.clone().filter(|&i| i < start));
                assert!(parked.rotated(end, threads.clone(), start).eq(expected));
            }
        }
    }

    #[test]
    fn snapshots_distinguish_ordinary_events_and_borrowed_slots() {
        let mut set = Parked::<7>::default();
        for n in [0, 3, 9, 62, 64, 415, 418, 439] {
            set.sleep(n, false);
        }
        for n in [2, 17, 63, 65, 416] {
            set.ordinary(n);
        }
        for (end, threads) in [
            (0, 0..0),
            (8, 4..64),
            (64, 416..440),
            (63, 63..66),
            (65, 415..440),
        ] {
            let all = (0..end).chain(threads.start.max(end)..threads.end);
            let allowed = all.filter(|i| ![0, 3, 9, 62, 64, 415, 418, 439].contains(i));
            let events = allowed
                .clone()
                .filter(|i| ![2, 17, 63, 65, 416].contains(i));
            assert!(set.candidates(end, threads.clone()).eq(allowed));
            assert!(set.events(end, threads).eq(events));
        }
        let mut snapshot = set.events(64, 440..440);
        set.clear();
        assert!(!snapshot.any(|n| n == 0 || n == 63));
        assert_eq!(set.events(64, 440..440).count(), 64);
    }

    #[test]
    fn multiword_rotation_keeps_the_snapshot_across_a_wrap() {
        let mut parked = Parked::<7>::default();
        for slot in [0, 65, 67, 127, 128, 416] {
            parked.sleep(slot, true);
        }
        let mut scan = parked.rotated(130, 416..420, 66);
        assert_eq!(scan.next(), Some(66));
        // Reservations, wakes and new sleepers affect the next scan only.
        parked.clear();
        parked.sleep(68, false);
        let rest = (67..130)
            .chain(416..420)
            .chain(0..66)
            .filter(|i| ![0, 65, 67, 127, 128, 416].contains(i));
        assert!(scan.by_ref().eq(rest));
        assert_eq!(scan.next(), None);
        assert_eq!(scan.next(), None);
        assert!(
            parked
                .rotated(130, 416..420, 66)
                .eq((66..130).chain(416..420).chain(0..66).filter(|i| *i != 68))
        );
    }

    #[test]
    fn half_open_word_boundaries() {
        let mut parked = Parked::<7>::default();
        for n in 0..=416 {
            if n > 0 && n % 7 == 0 {
                parked.sleep(n - 1, true);
            }
            let actual = parked.candidates(n, 416..440).collect::<Vec<_>>();
            let expected = (0..n)
                .filter(|i| (i + 1) % 7 != 0)
                .chain(416..440)
                .collect::<Vec<_>>();
            assert_eq!(actual, expected);
        }
    }
}

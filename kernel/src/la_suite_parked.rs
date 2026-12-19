// SPDX-License-Identifier: GPL-3.0-only
//! Skip stable ordinary tasks and private local I/O waits. The task remains
//! authoritative. A change in endpoint readiness or a signal discards the
//! index before dispatch. Membership never hides a task from process APIs.

use core::ops::Range;

#[derive(Clone, Copy)]
pub(crate) struct Parked<const N: usize> {
    masks: [u64; N],
    ordinary: [u64; N],
    indefinite: bool,
    generation: u64,
}

impl<const N: usize> Default for Parked<N> {
    fn default() -> Self {
        Self {
            masks: [0; N],
            ordinary: [0; N],
            indefinite: false,
            generation: 0,
        }
    }
}

impl<const N: usize> Parked<N> {
    pub(crate) fn sleep(&mut self, slot: usize, indefinite: bool) {
        self.indefinite |= indefinite;
        self.masks[slot / 64] |= 1 << (slot % 64);
    }

    pub(crate) fn clear(&mut self) {
        self.ordinary.fill(0);
        self.unpark();
    }

    pub(crate) fn forget_ordinary(&mut self, slot: usize) {
        self.ordinary[slot / 64] &= !(1 << (slot % 64));
    }

    pub(crate) fn ordinary(&mut self, slot: usize) {
        self.ordinary[slot / 64] |= 1 << (slot % 64);
    }

    fn unpark(&mut self) {
        self.indefinite = false;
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
        if let Some(queue) = transfer
            && generation == self.generation.wrapping_add(1)
        {
            // Only a private anonymous reader on a *different* pinned
            // queue can stay parked across this single transition.
            self.indefinite = false;
            for (i, word) in self.masks.iter_mut().enumerate() {
                let mut pending = *word;
                while pending != 0 {
                    let bit = pending.trailing_zeros() as usize;
                    if readers[i * 64 + bit].is_none_or(|q| q == queue) {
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
        mut self,
        end: usize,
        threads: Range<usize>,
    ) -> impl Iterator<Item = usize> {
        for (wait, normal) in self.masks.iter_mut().zip(self.ordinary) {
            *wait |= normal;
        }
        self.candidates(end, threads)
    }

    pub(crate) fn candidates(
        self,
        end: usize,
        threads: Range<usize>,
    ) -> impl Iterator<Item = usize> {
        let range = move |range: Range<usize>| {
            (range.start / 64..range.end.div_ceil(64)).flat_map(move |word| {
                let base = word * 64;
                let mut bits = !self.masks[word]
                    & (u64::MAX << range.start.saturating_sub(base))
                    & (u64::MAX >> (base + 64).saturating_sub(range.end));
                core::iter::from_fn(move || {
                    if bits == 0 {
                        return None;
                    }
                    let index = bits.trailing_zeros();
                    bits &= bits - 1;
                    Some(base + index as usize)
                })
            })
        };
        // Threads can borrow high process slots. Fork and reap move the
        // process frontier through that range, so visit overlaps once.
        range(0..end).chain(range(threads.start.max(end)..threads.end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

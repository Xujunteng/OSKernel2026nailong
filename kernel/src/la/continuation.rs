// SPDX-License-Identifier: GPL-3.0-only
//! Restrict the same-page return idea in team A's #101 (2e4356a) to
//! synchronous file and clock calls. Each single-hart suite address space
//! owns one record, which is consumed on the very next entry.
use core::cell::Cell;

#[derive(Default)]
pub(super) struct Continuation(Cell<Option<(usize, usize)>>);

impl Continuation {
    pub(super) fn invalidate(&self) {
        self.0.set(None);
    }

    pub(super) fn trapped(&self, task: usize, pc: usize, syscall: usize, status: usize) {
        // No IRQ or exception retry. ECODE 11 is a PLV3 syscall. Never
        // retain a temporary NX refill across a fault or cross-page return.
        let eligible = (status >> 16) & 0x3f == 11
            && status & 0x1fff == 0
            && matches!(syscall, 62..=64 | 113)
            && pc % 4096 < 4096 - 4;
        self.0.set(eligible.then(|| (task, pc + 4)));
    }

    pub(super) fn consume(&self, task: usize, pc: usize) -> bool {
        self.0.take() == Some((task, pc))
    }
}

#[cfg(test)]
mod tests {
    use super::Continuation;
    const CALL: usize = 11 << 16;

    #[test]
    fn resume_once_at_the_next_instruction_in_the_same_task() {
        let c = Continuation::default();
        assert!(!c.consume(1, 0x2004));
        for nr in [62, 63, 64, 113] {
            c.trapped(1, 0x2000, nr, CALL);
            assert!(c.consume(1, 0x2004));
            assert!(!c.consume(1, 0x2004));
        }
        for (task, pc) in [(2, 0x2004), (1, 0x2000), (1, 0x2100)] {
            c.trapped(1, 0x2000, 64, CALL);
            assert!(!c.consume(task, pc));
        }
    }

    #[test]
    fn edits_irqs_faults_and_page_boundaries_cancel_reuse() {
        let c = Continuation::default();
        c.trapped(1, 0x2000, 63, CALL);
        c.invalidate();
        assert!(!c.consume(1, 0x2004));
        for (pc, nr, status) in [
            (0x2ffc, 63, CALL),
            (0x2000, 63, CALL | (1 << 11)),
            (0x2000, 63, 3 << 16),
            (0x2000, 63, 4 << 16),
            (0x2000, 220, CALL),
            (0x2000, 226, CALL),
        ] {
            c.trapped(1, pc, nr, status);
            assert!(!c.consume(1, pc + 4));
        }
    }
}

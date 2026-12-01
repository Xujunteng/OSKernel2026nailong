// SPDX-License-Identifier: GPL-3.0-only
//! Linux signal dispositions shared by a thread group and per-thread pending masks.
//! LoongArch uses asm-generic/signal.h: a 64-bit kernel sigset and no sa_restorer.

const EINVAL: isize = -22;
const EOPNOTSUPP: isize = -95;
const SIGKILL: u32 = 9;
const SIGCHLD: u32 = 17;
const SIGSTOP: u32 = 19;
const UNMASKABLE: u64 = bit(SIGKILL) | bit(SIGSTOP);
const SA_ONSTACK: u64 = 0x0800_0000; // Without an alternate stack Linux uses the current stack.
const SA_RESTART: u64 = 0x1000_0000;

const fn bit(number: u32) -> u64 {
    1u64 << (number - 1)
}

pub(crate) fn validate_kill(number: usize) -> Result<(), isize> {
    match number as u32 {
        0..=17 | 23..=64 => Ok(()),
        18..=22 => Err(EOPNOTSUPP), // Job control.
        _ => Err(EINVAL),
    }
}

fn default_ignored(number: u32) -> bool {
    matches!(number, SIGCHLD | 23 | 28) // CHLD, URG, WINCH
}

/// Metadata returned on a later sigaction query. Kept in per-slot kernel
/// backing so the scheduler does not copy these tables onto its trap stack.
#[derive(Clone, Copy, Default)]
pub(crate) struct Action {
    pub handler: u64,
    pub flags: u64,
    pub mask: u64,
}
#[derive(Clone, Copy)]
pub(crate) struct Actions(pub [Action; 64]);

impl Actions {
    pub(crate) const EMPTY: Self = Self(
        [Action {
            handler: 0,
            flags: 0,
            mask: 0,
        }; 64],
    );

    pub(crate) fn reset_caught(&mut self) {
        for action in &mut self.0 {
            if action.handler > 1 {
                *action = Action::default();
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Signals {
    pub(crate) blocked: u64,
    pending: u64,
    ignored: u64,
    caught: u64,
    realtime: [u8; 33],
}

impl Signals {
    pub(crate) const EMPTY: Self = Self {
        blocked: 0,
        pending: 0,
        ignored: 0,
        caught: 0,
        realtime: [0; 33],
    };

    pub(crate) fn apply(&mut self, actions: &Actions, number: usize) {
        let signal = bit(number as u32);
        let handler = actions.0[number - 1].handler;
        self.ignored = (self.ignored & !signal) | (u64::from(handler == 1) * signal);
        self.caught = (self.caught & !signal) | (u64::from(handler > 1) * signal);
        if handler == 1 || (handler == 0 && default_ignored(number as u32)) {
            self.pending &= !signal;
            if number >= 32 {
                self.realtime[number - 32] = 0;
            }
        }
    }

    pub(crate) fn caught_ready(&self) -> Option<usize> {
        self.waited(!self.blocked & self.caught)
    }

    pub(crate) fn after_exec(&mut self) {
        self.caught = 0;
    }

    pub(crate) fn restore_mask(&mut self, mask: u64) {
        self.blocked = mask & !UNMASKABLE;
    }
    pub(crate) fn waited(&self, mask: u64) -> Option<usize> {
        let available = self.pending & mask & !UNMASKABLE;
        (available != 0).then(|| available.trailing_zeros() as usize + 1)
    }

    pub(crate) fn consume(&mut self, signal: usize) {
        if signal >= 32 {
            let count = &mut self.realtime[signal - 32];
            *count = count.saturating_sub(1);
            if *count != 0 {
                return;
            }
        }
        self.pending &= !bit(signal as u32);
    }

    /// SIGCHLD is observable by sigtimedwait when the caller has blocked it.
    pub(crate) fn child_pending(&mut self) -> bool {
        let sig = bit(SIGCHLD);
        let post = (self.blocked | self.caught) & sig != 0
            && self.ignored & sig == 0
            && self.pending & sig == 0;
        if post {
            self.pending |= sig;
        }
        post
    }

    pub(crate) fn fork(self) -> Self {
        Self {
            pending: 0,
            realtime: [0; 33],
            ..self
        }
    }

    pub(crate) fn send(&mut self, number: usize) -> Result<(), isize> {
        validate_kill(number)?;
        let number = number as u32;
        if number == 0
            || (default_ignored(number) && (self.caught | self.blocked) & bit(number) == 0)
        {
            return Ok(());
        }
        let signal = bit(number);
        // Standard signals coalesce. Even an ignored disposition can change
        // while a signal is blocked; discard unblocked ignored signals now.
        if self.ignored & signal == 0 || self.blocked & signal != 0 {
            if number >= 32 {
                let count = &mut self.realtime[number as usize - 32];
                *count = count.checked_add(1).ok_or(-11isize)?;
            }
            self.pending |= signal;
        }
        Ok(())
    }

    pub(crate) fn fatal(&self) -> Option<i32> {
        let ready = self.pending
            & !self.blocked
            & !self.ignored
            & !self.caught
            & !(bit(SIGCHLD) | bit(23) | bit(28));
        if ready & bit(SIGKILL) != 0 {
            return Some(SIGKILL as i32);
        }
        (ready != 0).then(|| ready.trailing_zeros() as i32 + 1)
    }

    pub(crate) fn sigprocmask(
        &mut self,
        args: [usize; 6],
        load: impl FnOnce(usize, &mut [u8]) -> Result<(), isize>,
        store: impl FnOnce(usize, &[u8]) -> Result<(), isize>,
    ) -> isize {
        let [how, set, old, size, ..] = args;
        if size != 8 {
            return EINVAL;
        }
        let mut next = self.blocked;
        if set != 0 {
            let mut bytes = [0; 8];
            if let Err(error) = load(set, &mut bytes) {
                return error;
            }
            let mask = u64::from_le_bytes(bytes) & !UNMASKABLE;
            next = match how as u32 {
                0 => next | mask,
                1 => next & !mask,
                2 => mask,
                _ => return EINVAL,
            };
        }
        if old != 0
            && let Err(error) = store(old, &self.blocked.to_le_bytes())
        {
            return error;
        }
        self.blocked = next;
        let discard = self.ignored & !next;
        self.pending &= !discard;
        for (index, count) in self.realtime.iter_mut().enumerate() {
            if discard & bit(32 + index as u32) != 0 {
                *count = 0;
            }
        }
        0
    }

    pub(crate) fn sigaction(
        &mut self,
        actions: &mut Actions,
        args: [usize; 6],
        load: impl FnOnce(usize, &mut [u8]) -> Result<(), isize>,
        store: impl FnOnce(usize, &[u8]) -> Result<(), isize>,
    ) -> isize {
        let [number, new, old, size, ..] = args;
        let number = number as u32;
        if size != 8 || !(1..=64).contains(&number) {
            return EINVAL;
        }
        let signal = bit(number);
        let index = (number - 1) as usize;
        let mut handler = 0u64;
        let mut flags = 0u64;
        let mut mask = 0u64;
        if new != 0 {
            if signal & UNMASKABLE != 0 {
                return EINVAL;
            }
            if let Err(error) = validate_kill(number as usize) {
                return error;
            }
            let mut wire = [0; 24];
            if let Err(error) = load(new, &mut wire) {
                return error;
            }
            handler = u64::from_le_bytes(wire[..8].try_into().unwrap());
            flags = u64::from_le_bytes(wire[8..16].try_into().unwrap());
            mask = u64::from_le_bytes(wire[16..].try_into().unwrap()) & !UNMASKABLE;
            // Explicit SIGCHLD ignore and SA_NOCLDWAIT change child reaping.
            if flags & !(SA_RESTART | SA_ONSTACK | 4 | 0x40000000 | 0x80000000) != 0
                || (handler == 1 && number == SIGCHLD)
            {
                return EOPNOTSUPP;
            }
        }
        if old != 0 {
            let mut wire = [0; 24];
            let old_action = actions.0[index];
            wire[..8].copy_from_slice(&old_action.handler.to_le_bytes());
            wire[8..16].copy_from_slice(&old_action.flags.to_le_bytes());
            wire[16..].copy_from_slice(&old_action.mask.to_le_bytes());
            if let Err(error) = store(old, &wire) {
                return error;
            }
        }
        if new != 0 {
            actions.0[index] = Action {
                handler,
                flags,
                mask,
            };
            self.apply(actions, number as usize);
        }
        0
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn setmask(signals: &mut Signals, how: usize, mask: u64) -> isize {
        signals.sigprocmask(
            [how, 11, 0, 8, 0, 0],
            |_, bytes| {
                bytes.copy_from_slice(&mask.to_le_bytes());
                Ok(())
            },
            |_, _| unreachable!(),
        )
    }

    fn action(handler: u64, flags: u64, mask: u64) -> [u8; 24] {
        let mut bytes = [0; 24];
        for (dst, word) in bytes.chunks_exact_mut(8).zip([handler, flags, mask]) {
            dst.copy_from_slice(&word.to_le_bytes());
        }
        bytes
    }

    fn install(
        signals: &mut Signals,
        table: &mut Actions,
        number: usize,
        bytes: [u8; 24],
    ) -> isize {
        signals.sigaction(
            table,
            [number, 11, 0, 8, 0, 0],
            |_, out| {
                out.copy_from_slice(&bytes);
                Ok(())
            },
            |_, _| unreachable!(),
        )
    }

    #[test]
    fn kernel_masks_coalesce_pending_signals_and_cannot_block_kill_or_stop() {
        let mut state = Signals::EMPTY;
        assert_eq!(setmask(&mut state, 2, u64::MAX), 0);
        assert_eq!(state.blocked, !UNMASKABLE);
        assert_eq!(state.send(0), Ok(()));
        assert_eq!(state.send(15), Ok(()));
        assert_eq!(state.send(15), Ok(()));
        assert_eq!(state.pending, bit(15));
        assert_eq!(state.fatal(), None);
        let child = state.fork();
        assert_eq!(child.blocked, state.blocked);
        assert_eq!(child.pending, 0);
        assert_eq!(setmask(&mut state, 1, bit(15)), 0);
        assert_eq!(state.fatal(), Some(15));
        assert_eq!(state.send(SIGKILL as usize), Ok(()));
        assert_eq!(state.fatal(), Some(SIGKILL as i32));
        assert_eq!(state.send(64), Ok(()));
        assert_eq!(state.send(65), Err(EINVAL));
    }

    #[test]
    fn dispositions_round_trip_the_loongarch_uapi_and_are_inherited() {
        let mut state = Signals::EMPTY;
        let mut table = Actions::EMPTY;
        let musl_mask = 0xfffffffc7fffffffu64;
        assert_eq!(
            install(&mut state, &mut table, 15, action(1, SA_RESTART, musl_mask)),
            0
        );
        assert_eq!(state.send(15), Ok(()));
        assert_eq!(state.pending, 0);
        let mut child = state.fork();
        let mut child_table = table;
        let mut result = [0u8; 24];
        let status = child.sigaction(
            &mut child_table,
            [15, 0, 11, 8, 0, 0],
            |_, _| unreachable!(),
            |_, bytes| {
                result.copy_from_slice(bytes);
                Ok(())
            },
        );
        assert_eq!(status, 0);
        assert_eq!(result, action(1, SA_RESTART, musl_mask & !UNMASKABLE));
        assert_eq!(
            install(&mut child, &mut child_table, 15, action(0, 0, 0)),
            0
        );
        assert_eq!(child.send(15), Ok(()));
        assert_eq!(child.fatal(), Some(15));
        assert_eq!(state.fatal(), None);
    }

    #[test]
    fn changing_to_ignored_discards_pending_and_unblocking_discards_still_ignored() {
        let mut state = Signals::EMPTY;
        let mut table = Actions::EMPTY;
        assert_eq!(setmask(&mut state, 0, bit(15)), 0);
        state.send(15).unwrap();
        assert_eq!(install(&mut state, &mut table, 15, action(1, 0, 0)), 0);
        assert_eq!(state.pending, 0);
        state.send(15).unwrap();
        assert_eq!(state.pending, bit(15));
        assert_eq!(setmask(&mut state, 1, bit(15)), 0);
        assert_eq!(state.pending, 0);
        assert_eq!(state.fatal(), None);
        for n in [17, 23, 28] {
            state.send(n).unwrap();
            assert_eq!(state.pending, 0);
        }
    }

    #[test]
    fn caught_realtime_signals_queue_and_fork_only_inherits_the_disposition() {
        let mut signals = Signals::EMPTY;
        let mut actions = Actions::EMPTY;
        let sig = 33;
        assert_eq!(
            install(
                &mut signals,
                &mut actions,
                sig,
                action(0x4000, SA_ONSTACK | SA_RESTART | 4, 0)
            ),
            0
        );
        signals.restore_mask(bit(sig as u32));
        signals.send(sig).unwrap();
        signals.send(sig).unwrap();
        assert_eq!(signals.caught_ready(), None);
        assert_eq!(signals.waited(u64::MAX), Some(sig));
        assert_eq!(signals.fork().waited(u64::MAX), None);
        signals.restore_mask(0);
        assert_eq!(signals.caught_ready(), Some(sig));
        signals.consume(sig);
        assert_eq!(signals.caught_ready(), Some(sig));
        signals.consume(sig);
        assert_eq!(signals.caught_ready(), None);
        actions.reset_caught();
        signals.after_exec();
        signals.send(sig).unwrap();
        assert_eq!(signals.fatal(), Some(sig as i32));
        signals.restore_mask(bit(SIGCHLD));
        assert!(signals.child_pending());
        assert!(!signals.child_pending());
    }

    #[test]
    fn invalid_actions_masks_and_user_pointers_do_not_update_state() {
        let mut state = Signals::EMPTY;
        let mut table = Actions::EMPTY;
        for n in [0, 9, 19, 65] {
            assert_eq!(install(&mut state, &mut table, n, action(0, 0, 0)), EINVAL);
        }
        for n in [18, 20, 21, 22] {
            assert_eq!(
                install(&mut state, &mut table, n, action(0, 0, 0)),
                EOPNOTSUPP
            );
        }
        for (n, act) in [
            (17, action(1, 0, 0)),
            (15, action(0x4000, 0x10, 0)),
            (15, action(1, 2, 0)),
        ] {
            assert_eq!(install(&mut state, &mut table, n, act), EOPNOTSUPP);
        }
        assert_eq!(
            state.sigaction(
                &mut table,
                [15, 11, 0, 8, 0, 0],
                |_, _| Err(-14),
                |_, _| unreachable!()
            ),
            -14
        );
        assert_eq!(
            state.sigaction(
                &mut table,
                [15, 11, 42, 8, 0, 0],
                |_, b| {
                    b.copy_from_slice(&action(1, 0, 0));
                    Ok(())
                },
                |_, _| Err(-14)
            ),
            -14
        );
        assert_eq!(state.ignored, 0);
        assert_eq!(
            state.sigprocmask(
                [0, 11, 0, 16, 0, 0],
                |_, _| unreachable!(),
                |_, _| unreachable!()
            ),
            EINVAL
        );
        assert_eq!(setmask(&mut state, 3, bit(15)), EINVAL);
        assert_eq!(
            state.sigprocmask([0, 11, 42, 8, 0, 0], |_, _| Err(-14), |_, _| unreachable!()),
            -14
        );
        assert_eq!(
            state.sigprocmask(
                [0, 11, 42, 8, 0, 0],
                |_, b| {
                    b.copy_from_slice(&bit(15).to_le_bytes());
                    Ok(())
                },
                |_, _| Err(-14)
            ),
            -14
        );
        assert_eq!(state.blocked, 0);
    }
}

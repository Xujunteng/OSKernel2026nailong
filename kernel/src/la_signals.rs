// SPDX-License-Identifier: GPL-3.0-only
//! Linux signal dispositions shared by a thread group and per-thread pending masks.
//! LoongArch uses asm-generic/signal.h: a 64-bit kernel sigset and no sa_restorer.

#[path = "../../common/linux_child_status.rs"]
mod linux_child_status;

extern crate alloc;
use alloc::vec::Vec;

const EINVAL: isize = -22;
const EOPNOTSUPP: isize = -95;
const SIGKILL: u32 = 9;
const SIGCHLD: u32 = 17;
pub(crate) const SIGCONT: u32 = 18;
pub(crate) const SIGSTOP: u32 = 19;
const STOP_SIGNALS: u64 = bit(SIGSTOP) | bit(20) | bit(21) | bit(22);
const DEFAULT_IGNORED: u64 = bit(SIGCHLD) | bit(SIGCONT) | bit(23) | bit(28);
const UNMASKABLE: u64 = bit(SIGKILL) | bit(SIGSTOP);
pub(crate) const SA_NOCLDSTOP: u64 = 1;
pub(crate) const SA_ONSTACK: u64 = 0x0800_0000;
const SA_RESTART: u64 = 0x1000_0000;
// Historical glibc flag. Linux accepts it without storing a disposition bit.
const SA_INTERRUPT: u64 = 0x2000_0000;

const fn bit(number: u32) -> u64 {
    1u64 << (number - 1)
}

pub(crate) fn job_opposite_mask(number: u32) -> u64 {
    if number == SIGCONT {
        STOP_SIGNALS
    } else {
        bit(SIGCONT)
    }
}

pub(crate) fn validate_kill(number: usize) -> Result<(), isize> {
    match number as u32 {
        0..=64 => Ok(()),
        _ => Err(EINVAL),
    }
}

fn default_ignored(number: u32) -> bool {
    bit(number) & DEFAULT_IGNORED != 0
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

    /// 替换程序映像后，旧处理函数的地址已失去意义。仅重置捕获动作，
    /// 保留默认和忽略这两种不依赖旧地址空间的处置。
    pub(crate) fn reset_caught(&mut self) {
        for action in &mut self.0 {
            if action.handler > 1 {
                *action = Action::default();
            }
        }
    }
}

#[path = "../../common/linux_siginfo.rs"]
mod linux_siginfo;
pub(crate) use linux_siginfo::QueuedInfo as SignalInfo;

impl SignalInfo {
    pub(crate) const KERNEL: Self = Self {
        code: 128,
        errno: 0,
        fields: [0; 32],
    };

    pub(crate) fn process(pid: usize) -> Self {
        let mut info = Self {
            code: 0,
            ..Self::KERNEL
        };
        info.fields[..4].copy_from_slice(&(pid as i32).to_ne_bytes());
        info
    }

    pub(crate) fn bypasses_queue_limit(self, number: u32) -> bool {
        number < 32 && self.code >= 0
    }

    pub(crate) fn thread(pid: usize) -> Self {
        Self {
            code: -6,
            ..Self::process(pid)
        } // SI_TKILL
    }

    pub(crate) fn child(pid: usize, wait_status: i32) -> Self {
        let (code, status) = linux_child_status::decode(wait_status);
        let mut info = Self {
            code,
            ..Self::process(pid)
        };
        info.fields[8..12].copy_from_slice(&status.to_ne_bytes());
        info
    }

    pub(crate) fn timer(id: i32, overrun: i32, value: u64) -> Self {
        let mut info = Self {
            code: -2,
            ..Self::KERNEL
        };
        info.fields[..4].copy_from_slice(&id.to_ne_bytes());
        info.fields[4..8].copy_from_slice(&overrun.to_ne_bytes());
        info.fields[8..16].copy_from_slice(&value.to_ne_bytes());
        info
    }

    pub(crate) fn sigpoll(code: i32, band: i32, fd: i32) -> Self {
        let mut info = Self {
            code,
            ..Self::KERNEL
        };
        info.fields[..8].copy_from_slice(&i64::from(band).to_ne_bytes());
        info.fields[8..12].copy_from_slice(&fd.to_ne_bytes());
        info
    }

    pub(crate) fn write(self, signal: usize, wire: &mut [u8]) {
        wire[..4].copy_from_slice(&(signal as i32).to_ne_bytes());
        wire[4..8].copy_from_slice(&self.errno.to_ne_bytes());
        wire[8..12].copy_from_slice(&self.code.to_ne_bytes());
        // waitid uses a shorter prefix than signal frames and sigtimedwait.
        let len = self.fields.len().min(wire.len() - 16);
        wire[16..16 + len].copy_from_slice(&self.fields[..len]);
    }
}

/// Standard signals coalesce by number. Real-time signals keep their sender
/// information in FIFO order within each number, in either pending queue.
pub(crate) struct Pending {
    pub(crate) mask: u64,
    standard_info: [SignalInfo; 31],
    standard_records: u32,
    queued_info: Vec<(u8, SignalInfo)>,
}

impl Pending {
    pub(crate) const EMPTY: Self = Self {
        mask: 0,
        standard_info: [SignalInfo::KERNEL; 31],
        standard_records: 0,
        queued_info: Vec::new(),
    };

    pub(crate) fn records(&self) -> usize {
        self.standard_records.count_ones() as usize + self.queued_info.len()
    }

    /// 普通信号按位合并，重复到达时保留先前记录。实时信号尽量逐条保存。
    /// 若只能保留待处理位，实时信号仅允许 SI_USER 降级，其余返回 EAGAIN。
    pub(crate) fn queue(&mut self, number: u32, info: SignalInfo, room: bool) -> Result<(), isize> {
        let signal = bit(number);
        if number < 32 {
            if self.mask & signal != 0 {
                return Ok(());
            }
            if room && number != SIGKILL {
                self.standard_info[number as usize - 1] = info;
                self.standard_records |= signal as u32;
            }
        } else if room && self.queued_info.try_reserve(1).is_ok() {
            self.queued_info.push((number as u8, info));
        } else if info.code != 0 {
            // Only SI_USER can fall back to a bare realtime bit. Self
            // delivery of a positive code must keep the supplied payload.
            return Err(-11);
        }
        // kill(2) still sets a pending bit if the queue cannot hold siginfo.
        self.mask |= signal;
        Ok(())
    }

    pub(crate) fn discard(&mut self, bits: u64) {
        let bits = bits & self.mask;
        self.mask &= !bits;
        self.standard_records &= !(bits as u32);
        if bits >> 31 != 0 {
            self.queued_info
                .retain(|&(n, _)| bits & bit(u32::from(n)) == 0);
        }
    }

    pub(crate) fn info(&self, signal: usize) -> SignalInfo {
        if signal < 32 && self.standard_records & bit(signal as u32) as u32 != 0 {
            return self.standard_info[signal - 1];
        }
        if signal >= 32
            && let Some((_, info)) = self
                .queued_info
                .iter()
                .find(|&&(n, _)| usize::from(n) == signal)
        {
            return *info;
        }
        SignalInfo::process(0) // Linux synthesizes SI_USER with pid 0 for a bare bit.
    }

    // 消费一条实时记录后，同一编号仍可能排有其他记录。待处理位表示
    // 这个编号还有工作，与队列条数并非一一对应。
    pub(crate) fn consume(&mut self, signal: usize) {
        if signal >= 32
            && let Some(index) = self
                .queued_info
                .iter()
                .position(|&(n, _)| usize::from(n) == signal)
        {
            self.queued_info.remove(index);
            if self.queued_info[index..]
                .iter()
                .any(|&(n, _)| usize::from(n) == signal)
            {
                return;
            }
        }
        let bit = bit(signal as u32);
        self.standard_records &= !(bit as u32);
        self.mask &= !bit;
    }
}

pub(crate) struct Signals {
    pub(crate) blocked: u64,
    pub(crate) pending: Pending,
    ignored: u64,
    caught: u64,
}

impl Signals {
    pub(crate) const EMPTY: Self = Self {
        blocked: 0,
        pending: Pending::EMPTY,
        ignored: 0,
        caught: 0,
    };

    pub(crate) fn ignored_mask(&self) -> u64 {
        self.ignored | (DEFAULT_IGNORED & !self.caught)
    }
    pub(crate) fn apply(&mut self, actions: &Actions, number: usize) {
        let signal = bit(number as u32);
        let handler = actions.0[number - 1].handler;
        self.ignored = (self.ignored & !signal) | (u64::from(handler == 1) * signal);
        self.caught = (self.caught & !signal) | (u64::from(handler > 1) * signal);
        if handler == 1 || (handler == 0 && default_ignored(number as u32)) {
            self.pending.discard(signal);
        }
    }

    pub(crate) fn caught_ready(&self, shared: u64) -> Option<usize> {
        self.waited(!self.blocked & self.caught, shared)
    }

    pub(crate) fn after_exec(&mut self) {
        self.caught = 0;
    }

    pub(crate) fn restore_mask(&mut self, mask: u64) {
        self.blocked = mask & !UNMASKABLE;
        self.pending.discard(self.ignored_mask() & !self.blocked);
    }

    // Linux dequeues thread-directed signals before the shared queue.
    pub(crate) fn waited(&self, mask: u64, shared: u64) -> Option<usize> {
        let mask = mask & !UNMASKABLE;
        let private = self.pending.mask & mask;
        let available = if private != 0 { private } else { shared & mask };
        (available != 0).then(|| available.trailing_zeros() as usize + 1)
    }

    pub(crate) fn fork(&self) -> Self {
        Self {
            blocked: self.blocked,
            ignored: self.ignored,
            caught: self.caught,
            ..Self::EMPTY
        }
    }

    pub(crate) fn send(
        &mut self,
        number: usize,
        info: SignalInfo,
        room: bool,
    ) -> Result<(), isize> {
        validate_kill(number)?;
        let number = number as u32;
        if number != 0 && self.accepts(number) {
            self.pending.queue(number, info, room)?;
        }
        Ok(())
    }

    pub(crate) fn accepts(&self, number: u32) -> bool {
        self.ignored_mask() & !self.blocked & bit(number) == 0
    }

    // Stop and continue cancel their opposite pending signals at generation
    // time across all threads, regardless of the new signal's disposition.
    pub(crate) fn cancel_job_opposite(&mut self, number: u32) {
        self.pending.discard(job_opposite_mask(number));
    }

    pub(crate) fn default_stop(&self, shared: u64) -> Option<usize> {
        let ready = (self.pending.mask | shared)
            & STOP_SIGNALS
            & !(self.blocked | self.ignored | self.caught);
        (ready != 0).then(|| ready.trailing_zeros() as usize + 1)
    }

    pub(crate) fn kill_pending(&self, shared: u64) -> bool {
        (self.pending.mask | shared) & bit(SIGKILL) != 0
    }

    pub(crate) fn fatal(&self, shared: u64) -> Option<i32> {
        let ready = (self.pending.mask | shared)
            & !self.blocked
            & !self.ignored
            & !self.caught
            & !(DEFAULT_IGNORED | STOP_SIGNALS);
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
        // 旧掩码复制失败时前面已返回，调用方仍按原掩码接收信号。
        self.restore_mask(next);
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
            let mut wire = [0; 24];
            if let Err(error) = load(new, &mut wire) {
                return error;
            }
            handler = u64::from_le_bytes(wire[..8].try_into().unwrap());
            flags = u64::from_le_bytes(wire[8..16].try_into().unwrap()) & !SA_INTERRUPT;
            mask = u64::from_le_bytes(wire[16..].try_into().unwrap()) & !UNMASKABLE;
            // Explicit SIGCHLD ignore and SA_NOCLDWAIT change child reaping.
            if flags & !(SA_RESTART | SA_ONSTACK | SA_NOCLDSTOP | 4 | 0x40000000 | 0x80000000) != 0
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
        assert_eq!(state.send(0, SignalInfo::process(6), true), Ok(()));
        assert_eq!(state.send(15, SignalInfo::process(6), true), Ok(()));
        assert_eq!(state.send(15, SignalInfo::process(6), true), Ok(()));
        assert_eq!(state.pending.mask, bit(15));
        assert_eq!(state.fatal(0), None);
        let child = state.fork();
        assert_eq!(child.blocked, state.blocked);
        assert_eq!(child.pending.mask, 0);
        assert_eq!(setmask(&mut state, 1, bit(15)), 0);
        assert_eq!(state.fatal(0), Some(15));
        assert_eq!(
            state.send(SIGKILL as usize, SignalInfo::process(6), true),
            Ok(())
        );
        assert_eq!(state.fatal(0), Some(SIGKILL as i32));
        assert_eq!(state.send(64, SignalInfo::process(6), true), Ok(()));
        assert_eq!(state.send(65, SignalInfo::process(6), true), Err(EINVAL));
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
        assert_eq!(state.send(15, SignalInfo::process(6), true), Ok(()));
        assert_eq!(state.pending.mask, 0);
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
        assert_eq!(child.send(15, SignalInfo::process(6), true), Ok(()));
        assert_eq!(child.fatal(0), Some(15));
        assert_eq!(state.fatal(0), None);
    }

    #[test]
    fn changing_to_ignored_discards_pending_and_unblocking_discards_still_ignored() {
        let mut state = Signals::EMPTY;
        let mut table = Actions::EMPTY;
        assert_eq!(setmask(&mut state, 0, bit(15)), 0);
        state.send(15, SignalInfo::process(6), true).unwrap();
        assert_eq!(install(&mut state, &mut table, 15, action(1, 0, 0)), 0);
        assert_eq!(state.pending.mask, 0);
        state.send(15, SignalInfo::process(6), true).unwrap();
        assert_eq!(state.pending.mask, bit(15));
        assert_eq!(setmask(&mut state, 1, bit(15)), 0);
        assert_eq!(state.pending.mask, 0);
        assert_eq!(state.fatal(0), None);
        for n in [17, 23, 28] {
            state.send(n, SignalInfo::process(6), true).unwrap();
            assert_eq!(state.pending.mask, 0);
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
        signals.send(sig, SignalInfo::process(6), true).unwrap();
        signals.send(sig, SignalInfo::process(6), true).unwrap();
        assert_eq!(signals.caught_ready(0), None);
        assert_eq!(signals.waited(u64::MAX, 0), Some(sig));
        assert_eq!(signals.fork().waited(u64::MAX, 0), None);
        signals.restore_mask(0);
        assert_eq!(signals.caught_ready(0), Some(sig));
        signals.pending.consume(sig);
        assert_eq!(signals.caught_ready(0), Some(sig));
        signals.pending.consume(sig);
        assert_eq!(signals.caught_ready(0), None);
        actions.reset_caught();
        signals.after_exec();
        signals.send(sig, SignalInfo::process(6), true).unwrap();
        assert_eq!(signals.fatal(0), Some(sig as i32));
        signals.restore_mask(bit(SIGCHLD));
        let child = SignalInfo::child(7, 3 << 8);
        signals.send(SIGCHLD as usize, child, true).unwrap();
        signals
            .send(SIGCHLD as usize, SignalInfo::child(8, 9), true)
            .unwrap();
        assert_eq!(signals.pending.info(SIGCHLD as usize), child);
    }

    #[test]
    fn realtime_payload_cannot_downgrade_to_a_bare_bit() {
        let mut signals = Signals::EMPTY;
        let plain = SignalInfo::process(7);
        let queued = SignalInfo { code: 1, ..plain };
        assert_eq!(signals.send(33, queued, false), Err(-11));
        assert_eq!(signals.pending.mask, 0);
        assert_eq!(signals.send(33, plain, false), Ok(()));
        assert_eq!(signals.pending.mask, bit(33));
        assert_eq!(signals.pending.records(), 0);
    }

    #[test]
    fn signal_origin_coalesces_for_standard_signals_and_queues_for_realtime() {
        let mut signals = Signals::EMPTY;
        let process = SignalInfo::process(7);
        let thread = SignalInfo::thread(12);
        signals.send(10, thread, true).unwrap();
        signals.send(10, process, true).unwrap();
        assert_eq!(signals.pending.info(10), thread);
        signals.pending.consume(10);
        signals.send(10, process, true).unwrap();
        assert_eq!(signals.pending.info(10), process);

        for (sig, sender) in [(33, thread), (34, process), (33, process)] {
            signals.send(sig, sender, true).unwrap();
        }
        let mut info = [0; 128];
        signals.pending.info(33).write(33, &mut info);
        let field = |i: usize| i32::from_le_bytes(info[i..i + 4].try_into().unwrap());
        assert_eq!((field(0), field(8), field(16), field(20)), (33, -6, 12, 0));
        signals.pending.consume(33);
        assert_eq!(signals.pending.info(34), process);
        assert_eq!(signals.pending.info(33), process);
        let mut actions = Actions::EMPTY;
        assert_eq!(install(&mut signals, &mut actions, 33, action(1, 0, 0)), 0);
        assert_eq!(signals.waited(bit(33), 0), None);
        assert_eq!(signals.pending.queued_info.len(), 1);
        assert_eq!(signals.fork().waited(u64::MAX, 0), None);
    }

    #[test]
    fn job_signals_cancel_opposites_and_only_default_stop_is_waitable() {
        let mut state = Signals::EMPTY;
        let mut table = Actions::EMPTY;
        let sender = SignalInfo::process(7);
        assert_eq!(install(&mut state, &mut table, 20, action(0x4000, 0, 0)), 0);
        state.send(20, sender, true).unwrap();
        assert_eq!(state.caught_ready(0), Some(20));
        assert_eq!(state.default_stop(0), None);

        state.send(21, sender, true).unwrap();
        state.send(19, sender, true).unwrap();
        assert_eq!(state.fatal(0), None);
        assert_eq!(state.default_stop(0), Some(19));
        state.cancel_job_opposite(SIGCONT);
        assert_eq!(state.pending.mask, 0);

        state.restore_mask(bit(SIGCONT));
        state.send(SIGCONT as usize, sender, true).unwrap();
        assert_eq!(state.pending.mask, bit(SIGCONT));
        state.cancel_job_opposite(22);
        assert_eq!(state.pending.mask, 0);
        for (status, expected_code, expected_signal) in [(0x147f, 5, 20), (0xffff, 6, 18)] {
            let info = SignalInfo::child(9, status);
            let mut wire = [0u8; 28];
            info.write(17, &mut wire);
            let field = |pos: usize| i32::from_ne_bytes(wire[pos..pos + 4].try_into().unwrap());
            assert_eq!(
                (field(16), field(8), field(24)),
                (9, expected_code, expected_signal)
            );
        }
    }

    #[test]
    fn legacy_interrupt_is_ignored_without_changing_restart() {
        let mut state = Signals::EMPTY;
        let mut table = Actions::EMPTY;
        for flags in [0, SA_RESTART] {
            let act = action(0x4000, flags | SA_INTERRUPT, bit(14));
            assert_eq!(install(&mut state, &mut table, 14, act), 0);
            let saved = table.0[13];
            assert_eq!(saved.flags, flags);
            assert_eq!(saved.mask, bit(14));
            assert_eq!(saved.handler, 0x4000);
        }
    }

    #[test]
    fn invalid_actions_masks_and_user_pointers_do_not_update_state() {
        let mut state = Signals::EMPTY;
        let mut table = Actions::EMPTY;
        for n in [0, 9, 19, 65] {
            assert_eq!(install(&mut state, &mut table, n, action(0, 0, 0)), EINVAL);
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

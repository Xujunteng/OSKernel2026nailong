// SPDX-License-Identifier: GPL-3.0-only
//! Linux timerfd descriptors (timerfd_create, timerfd_settime, timerfd_gettime).
use super::pipe::{IoError, IoResult};
use super::{
    EAGAIN, EINVAL, ENFILE, FileState, Metadata, O_CLOEXEC, O_NONBLOCK, Object, POLLIN, POLLRDNORM,
    Result, User,
};

const SLOTS: usize = 64;
pub(super) const FIRST_INODE: u32 = super::epoll::FIRST_INODE - SLOTS as u32;

const CLOCK_REALTIME: i32 = 0;
const CLOCK_MONOTONIC: i32 = 1;
const CLOCK_BOOTTIME: i32 = 7;
const CLOCK_REALTIME_ALARM: i32 = 8;
const CLOCK_BOOTTIME_ALARM: i32 = 9;

const TFD_TIMER_ABSTIME: usize = 1;
const TFD_TIMER_CANCEL_ON_SET: usize = 2;

const NSEC_PER_SEC: u64 = 1_000_000_000;

#[cfg(test)]
mod test_clock {
    use core::sync::atomic::{AtomicU64, Ordering};
    static REALTIME: AtomicU64 = AtomicU64::new(1_700_000_000_000_000_000);
    static MONOTONIC: AtomicU64 = AtomicU64::new(1_000_000_000);

    pub(crate) fn set(realtime_ns: u64, monotonic_ns: u64) {
        REALTIME.store(realtime_ns, Ordering::Relaxed);
        MONOTONIC.store(monotonic_ns, Ordering::Relaxed);
    }

    pub(super) fn now(realtime: bool) -> u64 {
        if realtime {
            REALTIME.load(Ordering::Relaxed)
        } else {
            MONOTONIC.load(Ordering::Relaxed)
        }
    }
}

#[cfg(test)]
pub(crate) fn set_test_clocks(realtime_ns: u64, monotonic_ns: u64) {
    test_clock::set(realtime_ns, monotonic_ns);
}

fn clock_now_ns(clockid: i32) -> u64 {
    let realtime = matches!(clockid, CLOCK_REALTIME | CLOCK_REALTIME_ALARM);
    #[cfg(target_arch = "riscv64")]
    {
        if realtime {
            crate::timer::realtime_ns()
        } else {
            ((crate::timer::get_time() as u128 * u128::from(NSEC_PER_SEC))
                / crate::timer::frequency() as u128) as u64
        }
    }
    #[cfg(target_arch = "loongarch64")]
    {
        if realtime {
            crate::la::rtc::unix_nanoseconds().unwrap_or(0)
        } else {
            let hz = crate::la::constant_clock::frequency().unwrap_or(100_000_000);
            ((u128::from(crate::la::constant_clock::ticks()) * u128::from(NSEC_PER_SEC))
                / u128::from(hz)) as u64
        }
    }
    #[cfg(test)]
    {
        test_clock::now(realtime)
    }
}

#[derive(Clone, Copy)]
struct Slot {
    read_epoch: u64,
    used: bool,
    clockid: i32,
    armed: bool,
    deadline_ns: u64,
    interval_ns: u64,
    ticks: u64,
}

impl Slot {
    const EMPTY: Self = Self {
        used: false,
        clockid: 0,
        armed: false,
        deadline_ns: 0,
        interval_ns: 0,
        ticks: 0,
        read_epoch: 0,
    };

    fn pending_ticks(&self, now_ns: u64) -> u64 {
        if !self.armed || now_ns < self.deadline_ns {
            return self.ticks;
        }
        let extra = (now_ns - self.deadline_ns)
            .checked_div(self.interval_ns)
            .map_or(1, |periods| 1 + periods);
        self.ticks.saturating_add(extra)
    }

    fn advance(&mut self, now_ns: u64) {
        if !self.armed || now_ns < self.deadline_ns {
            return;
        }
        if let Some(periods) = (now_ns - self.deadline_ns).checked_div(self.interval_ns) {
            let fired = 1 + periods;
            self.ticks = self.ticks.saturating_add(fired);
            self.deadline_ns = self
                .deadline_ns
                .saturating_add(fired.saturating_mul(self.interval_ns));
        } else {
            self.ticks = self.ticks.saturating_add(1);
            self.armed = false;
        }
    }

    fn remaining_ns(&self, now_ns: u64) -> u64 {
        if !self.armed {
            return 0;
        }
        if now_ns < self.deadline_ns {
            return self.deadline_ns - now_ns;
        }
        let elapsed = now_ns - self.deadline_ns;
        elapsed
            .checked_rem(self.interval_ns)
            .map_or(0, |rem| self.interval_ns - rem)
    }
}

pub(super) struct TimerFds {
    slots: [Slot; SLOTS],
}

impl TimerFds {
    pub(super) const fn new() -> Self {
        Self {
            slots: [Slot::EMPTY; SLOTS],
        }
    }

    pub(super) fn reset(&mut self) {
        self.slots.fill(Slot::EMPTY);
    }

    pub(super) fn open(&mut self, clockid: i32) -> Result<usize> {
        let index = self
            .slots
            .iter()
            .position(|slot| !slot.used)
            .ok_or(ENFILE)?;
        self.slots[index] = Slot {
            used: true,
            clockid,
            armed: false,
            deadline_ns: 0,
            interval_ns: 0,
            ticks: 0,
            read_epoch: 0,
        };
        Ok(index)
    }

    pub(super) fn close(&mut self, index: usize) {
        self.slots[index] = Slot::EMPTY;
    }

    pub(super) fn read_epoch(&self, index: usize) -> u64 {
        self.slots[index].read_epoch
    }

    pub(super) fn events(&self, index: usize) -> (u16, u16) {
        let slot = &self.slots[index];
        let now_ns = clock_now_ns(slot.clockid);
        let ready = if slot.pending_ticks(now_ns) > 0 {
            POLLIN | POLLRDNORM
        } else {
            0
        };
        (ready, 0)
    }

    pub(super) fn info(&self, index: usize) -> (i32, u64, u64, u64) {
        let slot = &self.slots[index];
        let now_ns = clock_now_ns(slot.clockid);
        (
            slot.clockid,
            slot.pending_ticks(now_ns),
            slot.remaining_ns(now_ns),
            slot.interval_ns,
        )
    }

    pub(super) fn wait_ns(&self, index: usize) -> Option<u64> {
        let slot = &self.slots[index];
        if !slot.armed {
            return None;
        }
        let now_ns = clock_now_ns(slot.clockid);
        if slot.pending_ticks(now_ns) > 0 {
            return Some(0);
        }
        Some(slot.deadline_ns.saturating_sub(now_ns))
    }

    pub(super) fn next_wait_ns(&self) -> Option<u64> {
        let mut best: Option<u64> = None;
        for slot in &self.slots {
            if !slot.used || !slot.armed {
                continue;
            }
            let now_ns = clock_now_ns(slot.clockid);
            let rem = if slot.pending_ticks(now_ns) > 0 {
                0
            } else {
                slot.deadline_ns.saturating_sub(now_ns)
            };
            best = Some(best.map_or(rem, |cur| cur.min(rem)));
        }
        best
    }

    pub(super) fn metadata(index: usize) -> Metadata {
        Metadata {
            inode: FIRST_INODE + index as u32,
            mode: 0o000600,
            size: 0,
            uid: 0,
            gid: 0,
            rdev: 0,
            links: 1,
            blocks: 0,
            atime: (0, 0),
            mtime: (0, 0),
            ctime: (0, 0),
        }
    }
}

fn parse_timespec(raw: &[u8]) -> Result<u64> {
    let sec = i64::from_le_bytes(raw[0..8].try_into().unwrap());
    let nsec = i64::from_le_bytes(raw[8..16].try_into().unwrap());
    if sec < 0 || !(0..NSEC_PER_SEC as i64).contains(&nsec) {
        return Err(EINVAL);
    }
    Ok((sec as u64)
        .saturating_mul(NSEC_PER_SEC)
        .saturating_add(nsec as u64))
}

fn encode_itimerspec(interval_ns: u64, value_ns: u64) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[0..8].copy_from_slice(&(interval_ns / NSEC_PER_SEC).to_le_bytes());
    out[8..16].copy_from_slice(&(interval_ns % NSEC_PER_SEC).to_le_bytes());
    out[16..24].copy_from_slice(&(value_ns / NSEC_PER_SEC).to_le_bytes());
    out[24..32].copy_from_slice(&(value_ns % NSEC_PER_SEC).to_le_bytes());
    out
}

impl FileState {
    pub(super) fn timerfd_create<U: User>(&mut self, clockid: i32, flags: usize) -> Result<usize> {
        if !matches!(
            clockid,
            CLOCK_REALTIME
                | CLOCK_MONOTONIC
                | CLOCK_BOOTTIME
                | CLOCK_REALTIME_ALARM
                | CLOCK_BOOTTIME_ALARM
        ) {
            return Err(EINVAL);
        }
        let known = O_NONBLOCK | O_CLOEXEC;
        if flags & !known != 0 {
            return Err(EINVAL);
        }
        let fd = self.next_open_fd::<U>()?;
        let index = self.timerfds.open(clockid)?;
        self.install(fd, Object::TimerFd(index), 2 | flags);
        Ok(fd)
    }

    pub(super) fn timerfd_settime<U: User>(
        &mut self,
        fd: usize,
        flags: usize,
        new_ptr: usize,
        old_ptr: usize,
    ) -> Result<usize> {
        if flags & !(TFD_TIMER_ABSTIME | TFD_TIMER_CANCEL_ON_SET) != 0 {
            return Err(EINVAL);
        }
        let (_, file) = self.open_file(fd as i32 as isize as usize)?;
        let Object::TimerFd(index) = file.object else {
            return Err(EINVAL);
        };
        let mut raw = [0u8; 32];
        U::load(new_ptr, &mut raw)?;
        let interval_ns = parse_timespec(&raw[0..16])?;
        let value_ns = parse_timespec(&raw[16..32])?;

        let clockid = self.timerfds.slots[index].clockid;
        let now_ns = clock_now_ns(clockid);
        if old_ptr != 0 {
            let slot = &self.timerfds.slots[index];
            let old = encode_itimerspec(slot.interval_ns, slot.remaining_ns(now_ns));
            U::store(old_ptr, &old)?;
        }

        let slot = &mut self.timerfds.slots[index];
        slot.ticks = 0;
        if value_ns == 0 {
            slot.armed = false;
            slot.deadline_ns = 0;
            slot.interval_ns = 0;
        } else {
            slot.armed = true;
            slot.interval_ns = interval_ns;
            slot.deadline_ns = if flags & TFD_TIMER_ABSTIME != 0 {
                value_ns
            } else {
                now_ns.saturating_add(value_ns)
            };
        }
        self.pipes.generation = self.pipes.generation.wrapping_add(1);
        self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
        slot.read_epoch = slot.read_epoch.wrapping_add(1);
        Ok(0)
    }

    pub(super) fn timerfd_gettime<U: User>(&self, fd: usize, curr_ptr: usize) -> Result<usize> {
        let (_, file) = self.open_file(fd as i32 as isize as usize)?;
        let Object::TimerFd(index) = file.object else {
            return Err(EINVAL);
        };
        let slot = &self.timerfds.slots[index];
        let now_ns = clock_now_ns(slot.clockid);
        let out = encode_itimerspec(slot.interval_ns, slot.remaining_ns(now_ns));
        U::store(curr_ptr, &out)?;
        Ok(0)
    }

    pub(super) fn timerfd_read<U: User>(
        &mut self,
        index: usize,
        ptr: usize,
        len: usize,
        nonblock: bool,
    ) -> IoResult {
        if len < 8 {
            return Err(EINVAL.into());
        }
        let clockid = self.timerfds.slots[index].clockid;
        let now_ns = clock_now_ns(clockid);
        self.timerfds.slots[index].advance(now_ns);
        let ticks = self.timerfds.slots[index].ticks;
        if ticks == 0 {
            return Err(if nonblock {
                EAGAIN.into()
            } else {
                IoError::WouldBlock
            });
        }
        U::store(ptr, &ticks.to_le_bytes())?;
        // A periodic timer can expire again between two epoll waits.
        let slot = &mut self.timerfds.slots[index];
        slot.ticks = 0;
        slot.read_epoch = slot.read_epoch.wrapping_add(1);
        self.pipes.generation = self.pipes.generation.wrapping_add(1);
        self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
        Ok(8)
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) fn timerfd_wait_ns(&self, fd: usize) -> Option<u64> {
        let (_, file) = self.open_file(fd as i32 as isize as usize).ok()?;
        let Object::TimerFd(index) = file.object else {
            return None;
        };
        self.timerfds.wait_ns(index)
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) fn next_timerfd_wait_ns(&self) -> Option<u64> {
        self.timerfds.next_wait_ns()
    }
}

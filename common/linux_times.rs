// SPDX-License-Identifier: GPL-3.0-only
//! Linux CPU time accounting for the RISC-V and LoongArch 64-bit userspace ABIs.

#[path = "linux_itimer.rs"]
pub mod itimer;

/// Alarm clocks share the time and resolution of their base clocks.
/// This mapping applies only to reads, never to setting or arming clocks.
pub fn read_clock_id(clock: i32) -> i32 {
    match clock {
        8 => 0, // CLOCK_REALTIME_ALARM
        9 => 7, // CLOCK_BOOTTIME_ALARM
        _ => clock,
    }
}

/// Keep hardware ticks until copyout so many short dispatches, or short-lived
/// children, can contribute an entire userspace tick between them.
#[derive(Clone, Copy, Debug, Default)]
pub struct CpuTimes {
    /// Time spent executing user code in this task.
    pub user: u64,
    /// Time spent in the kernel on behalf of this task.
    pub system: u64,
    pub children_user: u64,
    pub children_system: u64,
}

impl CpuTimes {
    /// Both a new process and a newly forked child start with zero CPU time.
    pub const ZERO: Self = Self {
        user: 0,
        system: 0,
        children_user: 0,
        children_system: 0,
    };

    /// Split a user turn at the actual trap timestamp. Inline supervisor
    /// intervals have already elapsed and must be visible to this syscall.
    #[cfg(any(target_arch = "riscv64", test))]
    pub fn finish_user(&mut self, start: &mut u64, entered: u64, inline: u64) {
        let elapsed = entered.wrapping_sub(*start);
        let system = inline.min(elapsed);
        self.add_user(elapsed - system);
        self.add_system(system);
        *start = entered;
    }

    pub fn add_user(&mut self, delta: u64) {
        self.user = self.user.saturating_add(delta);
    }

    pub fn add_system(&mut self, delta: u64) {
        self.system = self.system.saturating_add(delta);
    }

    /// Call once, when wait consumes the zombie. Include only descendants
    /// that the child itself had already collected.
    pub fn reap(&mut self, child: Self) {
        self.children_user = self
            .children_user
            .saturating_add(child.user)
            .saturating_add(child.children_user);
        self.children_system = self
            .children_system
            .saturating_add(child.system)
            .saturating_add(child.children_system);
    }
}

/// Convert from a validated hardware frequency to the Linux USER_HZ of 100.
pub fn clock_ticks(raw: u64, frequency: u64) -> u64 {
    let ticks = u128::from(raw) * 100 / u128::from(frequency);
    ticks.min(u128::from(u64::MAX)) as u64
}

/// Encode the two CPU timevals in the Linux LP64 rusage. Neither port tracks
/// the other 14 resource counters yet. The timebase has been validated at boot.
pub fn rusage(user: u64, system: u64, hz: u64) -> [u8; 144] {
    let mut bytes = [0; 144];
    for (tv, ticks) in bytes[..32]
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .zip([user, system])
    {
        let micros = (u128::from(ticks % hz) * 1_000_000 / u128::from(hz)) as u64;
        tv[..8].copy_from_slice(&(ticks / hz).to_le_bytes());
        tv[8..].copy_from_slice(&micros.to_le_bytes());
    }
    bytes
}

/// A null tms pointer only requests elapsed monotonic ticks. A non-null
/// pointer receives four little-endian clock_t values via checked copyout.
pub fn times(
    ptr: usize,
    usage: CpuTimes,
    now: u64,
    frequency: u64,
    copyout: impl FnOnce(usize, &[u8]) -> Result<(), isize>,
) -> isize {
    if frequency == 0 {
        return -5; // EIO: no usable timebase
    }
    if ptr != 0 {
        let mut buf = [0; 32];
        let fields = [
            usage.user,
            usage.system,
            usage.children_user,
            usage.children_system,
        ];
        for (out, ticks) in buf.as_chunks_mut::<8>().0.iter_mut().zip(fields) {
            out.copy_from_slice(&clock_ticks(ticks, frequency).to_le_bytes());
        }
        if let Err(errno) = copyout(ptr, &buf) {
            return errno;
        }
    }
    clock_ticks(now, frequency) as isize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_intervals_keep_the_actual_trap_boundary() {
        let mut cpu = CpuTimes::ZERO;
        let mut start = 120;
        cpu.finish_user(&mut start, 200, 31);
        assert_eq!((start, cpu.user, cpu.system), (200, 49, 31));
        cpu.finish_user(&mut start, 205, 0);
        assert_eq!((start, cpu.user, cpu.system), (205, 54, 31));
        start = u64::MAX - 5;
        cpu.finish_user(&mut start, 3, 4);
        assert_eq!((start, cpu.user, cpu.system), (3, 59, 35));
    }

    #[test]
    fn writes_own_and_reaped_descendants_in_user_ticks() {
        let mut parent = CpuTimes::ZERO;
        parent.add_user(42);
        parent.add_system(31);
        let mut child = CpuTimes::ZERO;
        child.add_user(5);
        child.add_system(19);
        let mut grandchild = CpuTimes::ZERO;
        grandchild.add_user(6);
        grandchild.add_system(8);
        child.reap(grandchild);
        parent.reap(child);
        let mut buf = [0; 32];
        assert_eq!(
            times(16, parent, 991, 1_000, |ptr, bytes| {
                assert_eq!(ptr, 16);
                buf.copy_from_slice(bytes);
                Ok(())
            }),
            99
        );
        assert_eq!(
            core::array::from_fn(|i| u64::from_le_bytes(buf[8 * i..8 * i + 8].try_into().unwrap())),
            [4, 3, 1, 2]
        );
    }

    #[test]
    fn elapsed_only_and_invalid_copyout() {
        assert_eq!(
            times(0, CpuTimes::ZERO, 800, 400, |_, _| unreachable!()),
            200
        );
        assert_eq!(times(1, CpuTimes::ZERO, 800, 400, |_, _| Err(-14)), -14);
        assert_eq!(times(0, CpuTimes::ZERO, 0, 0, |_, _| unreachable!()), -5);
    }
}

// SPDX-License-Identifier: GPL-3.0-only
//! One guest wall clock for both 64-bit suite ABIs. Never reprogram the
//! emulated RTC or the monotonic counter used for scheduling and timeouts.
#[cfg(any(target_arch = "riscv64", test))]
#[path = "linux_timex.rs"]
mod timex;
#[cfg(any(target_arch = "riscv64", test))]
pub(crate) use timex::{counter_delay, discipline, tai};

// LA already disciplines the raw RTC and reprojects absolute waits in
// la_timex. Apply only the explicit clock_settime offset at this layer.
#[cfg(not(any(target_arch = "riscv64", test)))]
mod timex {
    use core::sync::atomic::{AtomicI64, Ordering};
    static OFFSET_NS: AtomicI64 = AtomicI64::new(0);

    pub(super) fn reset(_raw: u64, offset: i64) {
        OFFSET_NS.store(offset, Ordering::Relaxed);
    }

    pub(super) fn adjust(raw: u64) -> u64 {
        raw.saturating_add_signed(OFFSET_NS.load(Ordering::Relaxed))
    }
}
const NS: u128 = 1_000_000_000;

pub(crate) fn adjust(raw: u64) -> u64 {
    timex::adjust(raw)
}

/// 只有时钟类型、权限和用户时间值都通过检查后才提交偏移。
/// 已经登记的绝对墙钟等待需按新偏移重算，单调计数器本身继续向前。
pub(crate) fn set(
    clock: i32,
    address: usize,
    allowed: bool,
    ticks: u64,
    hz: u64,
    raw: impl FnOnce() -> Option<u64>,
    load: impl FnOnce(usize, &mut [u8]) -> Result<(), isize>,
) -> isize {
    if clock != 0 {
        return -22;
    }
    let value = match crate::linux_sleep::read_timespec(address, load) {
        Ok(ts) => ts.as_nanos(),
        Err(e) => return e,
    };
    if !allowed {
        return -1;
    }
    if value > i64::MAX as u128 || value < u128::from(ticks) * NS / u128::from(hz) {
        return -22;
    }
    let Some(now) = raw() else { return -5 };
    let Ok(offset) = i64::try_from(value as i128 - i128::from(now)) else {
        return -22;
    };
    commit_offset(now, offset);
    0
}

/// Commit a validated offset after all user-memory accesses have succeeded.
pub(crate) fn commit_offset(raw: u64, offset: i64) {
    timex::reset(raw, offset);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_bad_clock_and_addresses_and_allows_unprivileged_query() {
        let query = |id, addr| {
            discipline(
                id,
                addr,
                false,
                || Some(100_000_000_000),
                |_, _| Ok(()),
                |_, b| {
                    assert_eq!(b.len(), 208);
                    Ok(())
                },
            )
        };
        assert_eq!(query(12, 1), -22);
        assert_eq!(query(1, 1), -95);
        assert_eq!(query(0, 0), -14);
        assert_eq!(query(0, usize::MAX), -14);
        assert_eq!(query(0, 1), 5);
        assert_eq!(tai(23), 23);
        assert_eq!(counter_delay(23), 23);
    }

    #[test]
    fn only_a_valid_privileged_realtime_write_changes_the_guest_clock() {
        let write = |id, addr, cap, sec: i64, nsec: i64| {
            set(
                id,
                addr,
                cap,
                30,
                10,
                || Some(10_000_000_000),
                |_, b| {
                    b[..8].copy_from_slice(&sec.to_le_bytes());
                    b[8..].copy_from_slice(&nsec.to_le_bytes());
                    Ok(())
                },
            )
        };
        assert_eq!(write(0, 1, true, 20, 1), 0);
        assert_eq!(adjust(11_000_000_000), 21_000_000_001);
        assert_eq!(write(0, 1, false, 5, 0), -1);
        assert_eq!(write(0, 0, true, 5, 0), -14);
        assert_eq!(write(1, 1, true, 5, 0), -22);
        assert_eq!(write(0, 1, true, 2, 999_999_999), -22);
        assert_eq!(write(0, 1, true, 3, 1_000_000_000), -22);
        assert_eq!(write(0, 1, true, i64::MAX, 0), -22);
        assert_eq!(adjust(11_000_000_000), 21_000_000_001);
        assert_eq!(write(0, 1, true, 3, 0), 0);
        assert_eq!(adjust(10_000_000_010), 3_000_000_010);
        assert_eq!(write(0, 1, true, 10, 0), 0);
    }
}

// SPDX-License-Identifier: GPL-3.0-only
//! Linux nanosleep requests on the two 64-bit disk-suite ABIs.

/// Absolute requests retain the requested time scale across clock steps.
/// In particular ADJ_TAI can change the offset while the task sleeps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WallTarget {
    Realtime(u64),
    Tai(u64),
}

impl WallTarget {
    pub fn remaining(self, wall: u64, tai: impl FnOnce(u64) -> u64) -> u64 {
        match self {
            Self::Realtime(end) => end.saturating_sub(wall),
            Self::Tai(end) => end.saturating_sub(tai(wall)),
        }
    }
}

/// Read the complete user timespec and convert it to an absolute deadline on
/// the monotonic hardware clock. Round up: a positive sub-tick duration must
/// never become a request to resume immediately.
pub fn deadline(
    request: usize,
    now: u64,
    frequency: u64,
    read_user: impl FnOnce(usize, &mut [u8]) -> Result<(), isize>,
) -> Result<u64, isize> {
    let interval = read_timespec(request, read_user)?;
    Ok(now.saturating_add(ticks(interval, frequency)?))
}

/// Linux's signed, 64-bit timespec ABI. Reject malformed requests before waiting.
pub fn read_timespec(
    request: usize,
    read_user: impl FnOnce(usize, &mut [u8]) -> Result<(), isize>,
) -> Result<core::time::Duration, isize> {
    if request == 0 {
        return Err(-14); // EFAULT
    }
    let mut bytes = [0; 16];
    read_user(request, &mut bytes)?;
    let seconds = i64::from_le_bytes(bytes[..8].try_into().unwrap());
    let nanos = i64::from_le_bytes(bytes[8..].try_into().unwrap());
    if seconds < 0 || !(0..1_000_000_000).contains(&nanos) {
        return Err(-22); // EINVAL
    }
    Ok(core::time::Duration::new(seconds as u64, nanos as u32))
}

/// Round durations up to complete timer ticks, saturating distant deadlines.
pub fn ticks(interval: core::time::Duration, frequency: u64) -> Result<u64, isize> {
    if frequency == 0 {
        return Err(-5);
    }
    let hz = u128::from(frequency);
    let ticks = u128::from(interval.as_secs()) * hz
        + (u128::from(interval.subsec_nanos()) * hz).div_ceil(1_000_000_000);
    Ok(u64::try_from(ticks).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64, nanos: i64, now: u64, hz: u64) -> Result<u64, isize> {
        deadline(1, now, hz, |_, buf| {
            buf[..8].copy_from_slice(&seconds.to_le_bytes());
            buf[8..].copy_from_slice(&nanos.to_le_bytes());
            Ok(())
        })
    }

    #[test]
    fn relative_requests_round_up_and_saturate() {
        assert_eq!(at(0, 0, 17, 32_768), Ok(17));
        assert_eq!(at(0, 1, 17, 32_768), Ok(18));
        assert_eq!(at(1, 500_000_000, 17, 3), Ok(22));
        assert_eq!(at(1, 0, u64::MAX - 1, 10), Ok(u64::MAX));
        assert_eq!(at(i64::MAX, 999_999_999, 17, u64::MAX), Ok(u64::MAX));
    }

    #[test]
    fn invalid_fields_and_inaccessible_memory_return_errno() {
        for (sec, ns) in [(-1, 0), (0, -1), (0, 1_000_000_000)] {
            assert_eq!(at(sec, ns, 0, 10), Err(-22));
        }
        assert_eq!(deadline(0, 1, 10, |_, _| unreachable!()), Err(-14));
        assert_eq!(deadline(0x1ff8, 1, 10, |_, _| Err(-14)), Err(-14));
        assert_eq!(at(0, 0, 0, 0), Err(-5));
    }
}

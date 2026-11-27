// SPDX-License-Identifier: GPL-3.0-only
//! Linux gettimeofday for the 64-bit little-endian disk-suite ABIs.

/// `realtime_ns` supplies wall time since the Unix epoch. Each architecture's
/// copyout checks the complete user range for write permission before copying.
pub fn gettimeofday(
    args: [usize; 3],
    realtime_ns: impl FnOnce() -> Option<u64>,
    mut copyout: impl FnMut(usize, &[u8]) -> Result<(), isize>,
) -> isize {
    let [tv, tz, _] = args;
    if tv != 0 {
        let Some(ns) = realtime_ns() else { return -5 }; // EIO: unavailable RTC
        let seconds = (ns / 1_000_000_000) as i64;
        let micros = ((ns % 1_000_000_000) / 1_000) as i64;
        let mut timeval = [0; 16];
        timeval[..8].copy_from_slice(&seconds.to_le_bytes());
        timeval[8..].copy_from_slice(&micros.to_le_bytes());
        if let Err(errno) = copyout(tv, &timeval) {
            return errno;
        }
    }
    if tz != 0 {
        // Two 32-bit fields: minutes west of UTC, and DST correction.
        if let Err(errno) = copyout(tz, &[0; 8]) {
            return errno;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_epoch_and_truncated_microseconds_with_the_linux_layout() {
        let mut tv = [0; 16];
        let mut tz = [0xff; 8];
        assert_eq!(
            gettimeofday(
                [8, 24, 0],
                || Some(1_700_000_000_999_999_999),
                |addr, data| {
                    match addr {
                        8 => tv.copy_from_slice(data),
                        24 => tz.copy_from_slice(data),
                        _ => unreachable!(),
                    }
                    Ok(())
                }
            ),
            0
        );
        assert_eq!(
            i64::from_le_bytes(tv[..8].try_into().unwrap()),
            1_700_000_000
        );
        assert_eq!(i64::from_le_bytes(tv[8..].try_into().unwrap()), 999_999);
        assert_eq!(tz, [0; 8]);
    }

    #[test]
    fn skips_null_pointers_and_propagates_errors() {
        assert_eq!(gettimeofday([1, 0, 0], || None, |_, _| unreachable!()), -5);
        assert_eq!(
            gettimeofday([0; 3], || unreachable!(), |_, _| unreachable!()),
            0
        );
        assert_eq!(
            gettimeofday([0, 1, 0], || unreachable!(), |_, _| Err(-14)),
            -14
        );
        assert_eq!(
            gettimeofday(
                [1, 2, 0],
                || Some(0),
                |addr, _| {
                    assert_eq!(addr, 1);
                    Err(-14)
                }
            ),
            -14
        );
    }
}

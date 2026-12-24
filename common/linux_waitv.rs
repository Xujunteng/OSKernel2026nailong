// SPDX-License-Identifier: GPL-3.0-only
//! The two 64-bit ABIs use 24-byte futex_waitv descriptors.
//! Keep guest addresses out of the sleeping task. Only resolved keys survive.
use alloc::vec::Vec;
#[cfg(test)]
extern crate alloc;

pub(crate) fn validate(
    [base, count, flags, timeout, clock, _]: [usize; 6],
) -> Result<usize, isize> {
    let count = count as u32 as usize;
    if base == 0
        || flags as u32 != 0
        || !(1..=128).contains(&count)
        || (timeout != 0 && clock as u32 > 1)
    {
        return Err(-22);
    }
    Ok(count)
}

/// 调用方先用 `validate` 限定项数和时钟。这里只准备等待键，不修改等待队列。
/// 数组下标是唤醒结果的一部分，即使多个地址解析到同一键也不能按键排序。
pub(crate) fn collect<K>(
    base: usize,
    count: usize,
    mut load: impl FnMut(usize, &mut [u8]) -> Result<(), isize>,
    mut resolve: impl FnMut(usize, bool) -> Result<(K, u32), isize>,
) -> Result<Vec<K>, isize> {
    let mut descriptors = Vec::new();
    descriptors.try_reserve_exact(count).map_err(|_| -12isize)?;
    for i in 0..count {
        let mut bytes = [0u8; 24];
        load(base.checked_add(i * 24).ok_or(-14isize)?, &mut bytes)?;
        let value = u64::from_le_bytes(bytes[..8].try_into().unwrap());
        let address = usize::from_le_bytes(bytes[8..16].try_into().unwrap());
        let flags = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
        if !matches!(flags, 2 | 130) || bytes[20..] != [0; 4] || value > u32::MAX as u64 {
            return Err(-22);
        }
        descriptors.push((address, flags & 128 != 0, value as u32));
    }
    // 所有描述符通过格式检查后才解析等待键。保留原顺序，使唤醒下标对应用户数组。
    // 任何一项的值已改变就放弃整组，调用方不会拿到部分可入队的键。
    let mut keys = Vec::new();
    keys.try_reserve_exact(count).map_err(|_| -12isize)?;
    for (address, private, expected) in descriptors {
        let (key, actual) = resolve(address, private)?;
        if actual != expected {
            return Err(-11);
        }
        keys.push(key);
    }
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_bounds_and_clocks() {
        for count in [0, 129, usize::MAX] {
            assert_eq!(validate([8, count, 0, 0, 0, 0]), Err(-22));
        }
        assert_eq!(validate([8, 128, 0, 0, 7, 0]), Ok(128));
        assert_eq!(validate([8, 1, 0, 4, 7, 0]), Err(-22));
        assert_eq!(validate([8, 1, 1, 0, 1, 0]), Err(-22));
        assert_eq!(validate([0, 1, 0, 0, 1, 0]), Err(-22));
    }

    #[test]
    fn descriptor_validation_precedes_word_resolution() {
        for (offset, byte) in [(16, 1), (16, 3), (20, 1), (4, 1)] {
            let keys = collect::<usize>(
                8,
                2,
                |addr, bytes| {
                    bytes[16] = 2;
                    if addr == 32 {
                        bytes[offset] = byte;
                    }
                    Ok(())
                },
                |_, _| panic!("invalid descriptor reached resolution"),
            );
            assert_eq!(keys, Err(-22));
        }
    }

    #[test]
    fn preserves_index_and_private_flag_and_rejects_mismatch() {
        let load = |addr: usize, bytes: &mut [u8]| {
            bytes[8] = addr as u8;
            bytes[16] = if addr == 8 { 2 } else { 130 };
            Ok(())
        };
        let keys = collect(8, 2, load, |addr, private| Ok(((addr, private), 0))).unwrap();
        assert_eq!(keys, [(8, false), (32, true)]);
        assert_eq!(
            collect(8, 2, load, |addr, _| Ok((addr, u32::from(addr == 32)))),
            Err(-11)
        );
        assert_eq!(
            collect(usize::MAX - 8, 2, load, |addr, _| Ok((addr, 0))),
            Err(-14)
        );
    }
}

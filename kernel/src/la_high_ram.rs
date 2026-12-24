// SPDX-License-Identifier: GPL-3.0-only
//! LoongArch virt 高端内存。先保留原镜像、匿名页和文件页池，剩余的
//! 连续 RAM 才能给内核页表。用户映射和设备 DMA 都不能获得这个尾部。

pub(crate) const START: usize = 0x8000_0000;
pub(crate) const USER_BYTES: usize = 704 << 20;
pub(crate) const BANK_LIMIT: usize = 32;

/// 调用方已核对设备树和高端内存基址，并排除具名保留区。
/// 返回原进程池可用字节数和可完整容纳的额外页表组数。
pub(crate) fn layout(dtb: &[u8], reported: usize, bank_bytes: usize) -> Option<(usize, usize)> {
    let cap = USER_BYTES.checked_add(BANK_LIMIT.checked_mul(bank_bytes)?)?;
    let end = usable_high_ram(dtb, reported.min(cap))?;
    let banks = end.saturating_sub(USER_BYTES).checked_div(bank_bytes)?;
    Some((end.min(USER_BYTES), banks))
}

/// Use the high-bank prefix before its first firmware reservation.
fn usable_high_ram(dtb: &[u8], bytes: usize) -> Option<usize> {
    let read = |offset: usize| {
        Some(u32::from_be_bytes(dtb.get(offset..offset + 4)?.try_into().ok()?) as usize)
    };
    let offset = read(16)?;
    if offset < 40 || !offset.is_multiple_of(8) {
        return None;
    }
    let limit = read(8)?.min(read(12)?);
    let (records, _) = dtb.get(offset..limit)?.as_chunks::<16>();
    let mut end = START.checked_add(bytes)?;
    for record in records {
        let address = u64::from_be_bytes(record[..8].try_into().ok()?) as usize;
        let length = u64::from_be_bytes(record[8..].try_into().ok()?) as usize;
        if address == 0 && length == 0 {
            return Some(end - START);
        }
        if length != 0 && address < end && address.saturating_add(length) > START {
            end = address.max(START);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const BANK: usize = 445 * 4096;
    const LARGE: usize = 768 << 20;

    // Only the reservation block and its three header offsets reach layout().
    fn table(records: &[(usize, usize)]) -> [u8; 120] {
        let mut data = [0u8; 120];
        for (offset, value) in [(8, 120u32), (12, 120), (16, 40)] {
            data[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        }
        for (record, (start, size)) in data[40..].chunks_exact_mut(16).zip(records) {
            record[..8].copy_from_slice(&(*start as u64).to_be_bytes());
            record[8..].copy_from_slice(&(*size as u64).to_be_bytes());
        }
        data
    }

    #[test]
    fn keeps_all_user_bytes_before_reserving_whole_banks() {
        let data = table(&[]);
        for n in [
            0,
            1,
            1 << 20,
            USER_BYTES - 1,
            USER_BYTES,
            USER_BYTES + BANK - 1,
        ] {
            assert_eq!(layout(&data, n, BANK), Some((n.min(USER_BYTES), 0)));
        }
        for n in 1..=BANK_LIMIT {
            let bytes = USER_BYTES + n * BANK;
            assert_eq!(layout(&data, bytes, BANK), Some((USER_BYTES, n)));
            assert_eq!(layout(&data, bytes - 1, BANK), Some((USER_BYTES, n - 1)));
        }
        assert_eq!(layout(&data, LARGE, BANK), Some((USER_BYTES, BANK_LIMIT)));
        assert_eq!(layout(&data, usize::MAX, usize::MAX), None);
    }

    #[test]
    fn first_reservation_wins_even_if_unsorted_or_straddling() {
        let first = START + USER_BYTES + 2 * BANK;
        let data = table(&[(first + 3 * BANK, 1), (first - 1, 4096), (START - 1, 1)]);
        assert_eq!(layout(&data, LARGE, BANK), Some((USER_BYTES, 1)));
        assert_eq!(layout(&table(&[(START + 7, 1)]), LARGE, BANK), Some((7, 0)));
        assert_eq!(layout(&table(&[(START - 1, 2)]), LARGE, BANK), Some((0, 0)));
    }

    #[test]
    fn malformed_or_unterminated_reservations_disable_high_memory() {
        let mut data = table(&[(START, 1); 5]);
        assert_eq!(layout(&data, LARGE, BANK), None);
        assert_eq!(layout(&data[..39], LARGE, BANK), None);
        for offset in [0u32, 32, 41, 120, 128] {
            data[16..20].copy_from_slice(&offset.to_be_bytes());
            assert_eq!(layout(&data, LARGE, BANK), None);
        }
    }
}

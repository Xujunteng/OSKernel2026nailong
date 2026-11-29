// SPDX-License-Identifier: GPL-3.0-only
//! FAT directory modification date and two-second time, in UTC.
use super::{ENTRY, le16, rtc};

#[derive(Clone, Copy)]
pub(super) struct Modified {
    time: u16,
    date: u16,
}

impl Modified {
    pub(super) const UNSET: Self = Self { time: 0, date: 0 };

    pub(super) fn read(entry: &[u8; ENTRY]) -> Self {
        Self {
            time: le16(entry, 22),
            date: le16(entry, 24),
        }
    }

    pub(super) fn write(self, entry: &mut [u8; ENTRY]) {
        entry[22..24].copy_from_slice(&self.time.to_le_bytes());
        entry[24..26].copy_from_slice(&self.date.to_le_bytes());
    }

    pub(super) fn from_seconds(seconds: i64) -> Option<Self> {
        let [second, minute, hour, day, month, year, ..] =
            rtc::utc_calendar(seconds.try_into().ok()?)?;
        if !(80..=207).contains(&year) {
            return None;
        }
        Some(Self {
            time: ((hour << 11) | (minute << 5) | (second / 2)) as u16,
            date: (((year - 80) << 9) | ((month + 1) << 5) | day) as u16,
        })
    }

    pub(super) fn seconds(self) -> i64 {
        let year = 1980 + u32::from(self.date >> 9);
        let month = usize::from((self.date >> 5) & 15);
        let day = u32::from(self.date & 31);
        let [hour, minute, second] = [self.time >> 11, (self.time >> 5) & 63, (self.time & 31) * 2];
        if !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
            return 0;
        }
        let lengths = rtc::month_lengths(year);
        if day == 0 || day > lengths[month - 1] {
            return 0;
        }
        let leap_years = |y| y / 4 - y / 100 + y / 400;
        let days = (year - 1970) * 365 + leap_years(year - 1) - leap_years(1969)
            + lengths[..month - 1].iter().sum::<u32>()
            + day
            - 1;
        i64::from(days) * 86_400
            + i64::from(hour) * 3600
            + i64::from(minute) * 60
            + i64::from(second)
    }
}

#[cfg(test)]
mod tests {
    use super::Modified;

    #[test]
    fn validates_fat_dates_and_rounds_to_even_seconds() {
        let mut entry = [0; 32];
        assert_eq!(Modified::read(&entry).seconds(), 0);
        assert!(Modified::from_seconds(315_532_799).is_none());
        assert!(Modified::from_seconds(4_354_819_200).is_none());
        Modified::from_seconds(951_827_697)
            .unwrap()
            .write(&mut entry);
        assert_eq!(Modified::read(&entry).seconds(), 951_827_696);
    }
}

// SPDX-License-Identifier: GPL-3.0-only
//! Bounded printk history for the LoongArch suite. The producer may split a
//! line across formatting calls. Readers see only newline-terminated records.
const INFO: &[u8] = b"<6>";

pub(crate) struct KernelLog<const N: usize> {
    data: [u8; N],
    head: usize,
    len: usize,
    // The first complete bytes are readable; the rest form the pending line.
    complete: usize,
    skipping_long_line: bool,
}

impl<const N: usize> KernelLog<N> {
    pub(crate) const fn new() -> Self {
        assert!(N > INFO.len());
        Self {
            data: [0; N],
            head: 0,
            len: 0,
            complete: 0,
            skipping_long_line: false,
        }
    }

    fn first_record_len(&self, start: usize, len: usize) -> usize {
        (0..len)
            .position(|offset| self.data[(start + offset) % N] == b'\n')
            .expect("complete kernel log record")
            + 1
    }

    fn push_byte(&mut self, byte: u8) {
        self.data[(self.head + self.len) % N] = byte;
        self.len += 1;
    }

    pub(crate) fn append(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if self.skipping_long_line {
                self.skipping_long_line = byte != b'\n';
                continue;
            }
            let new_line = self.complete == self.len;
            let needed = if new_line { INFO.len() + 1 } else { 1 };
            while N - self.len < needed && self.complete > 0 {
                let removed = self.first_record_len(self.head, self.complete);
                self.head = (self.head + removed) % N;
                self.len -= removed;
                self.complete -= removed;
            }
            if N - self.len < needed {
                // This one unfinished record exceeds the entire ring. Skip
                // through its newline so a suffix cannot become a fake record.
                self.len = 0;
                self.skipping_long_line = byte != b'\n';
                continue;
            }
            if new_line {
                for &prefix in INFO {
                    self.push_byte(prefix);
                }
            }
            self.push_byte(byte);
            if byte == b'\n' {
                self.complete = self.len;
            }
        }
    }

    /// Linux SYSLOG_ACTION_READ_ALL returns the newest complete records that
    /// fit the supplied byte count. A repeated read does not drain history.
    pub(crate) fn read_all(&self, limit: usize) -> (&[u8], &[u8]) {
        let mut start = self.head;
        let mut count = self.complete;
        while count > limit {
            let removed = self.first_record_len(start, count);
            start = (start + removed) % N;
            count -= removed;
        }
        let first = count.min(N - start);
        (
            &self.data[start..start + first],
            &self.data[..count - first],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output<const N: usize>(log: &KernelLog<N>, limit: usize) -> Vec<u8> {
        let (a, b) = log.read_all(limit);
        [a, b].concat()
    }

    #[test]
    fn fragments_publish_each_line_once_after_its_newline() {
        let mut log = KernelLog::<32>::new();
        log.append(b"ab");
        assert!(output(&log, 32).is_empty());
        log.append(b"c\n\nnew");
        assert_eq!(output(&log, 32), b"<6>abc\n<6>\n");
        log.append(b"\n");
        assert_eq!(output(&log, 32), b"<6>abc\n<6>\n<6>new\n");
    }

    #[test]
    fn wrapped_reads_keep_newest_whole_records_and_do_not_consume_them() {
        let mut log = KernelLog::<15>::new();
        log.append(b"first\nxy\nz\n");
        let (a, b) = log.read_all(15);
        assert!(!a.is_empty() && !b.is_empty());
        assert_eq!([a, b].concat(), b"<6>xy\n<6>z\n");
        assert_eq!(output(&log, 10), b"<6>z\n");
        assert_eq!(output(&log, 5), b"<6>z\n");
        assert!(output(&log, 4).is_empty());
        assert!(output(&log, 0).is_empty());
        assert_eq!(output(&log, usize::MAX), b"<6>xy\n<6>z\n");
    }

    #[test]
    fn full_record_fits_and_oversized_lines_resynchronize_at_newline() {
        let mut log = KernelLog::<8>::new();
        log.append(b"1234\n");
        assert_eq!(output(&log, 8), b"<6>1234\n");
        log.append(b"12345\nA\n");
        assert_eq!(output(&log, 8), b"<6>A\n");
        log.append(b"12345678");
        log.append(b"continuation\nB\n");
        assert_eq!(output(&log, 8), b"<6>B\n");
    }
}

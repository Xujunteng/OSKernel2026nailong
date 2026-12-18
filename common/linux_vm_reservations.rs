// SPDX-License-Identifier: GPL-3.0-only
//! Sparse private anonymous and shared file VMAs outside the ordinary brk/mmap arena.
//! Use one bounded interval table per address space. An anonymous PROT_NONE reservation
//! does not cost a page-table entry or a backing slot for every virtual page.

use super::{EEXIST, ENOMEM, PAGE};
use core::ops::Range;

// LA uses a 39-bit user address space and its ELF loader bounds images to
// the first 38 bits. On Sv39 the window is below the signal trampoline;
// VmLayout disables it if an unusually high image or stack could overlap.
#[cfg(target_arch = "loongarch64")]
pub(super) const START: usize = 1 << 38;
#[cfg(not(target_arch = "loongarch64"))]
pub(super) const START: usize = 251 << 30;
// This is a virtual window, not an allocation of RAM. Leave the upper GiB
// on Sv39 clear for signal delivery. Both backends use 1 GiB directories.
pub(super) const SIZE: usize = if cfg!(target_arch = "loongarch64") {
    64 << 30
} else {
    4 << 30
};
const _: () = assert!(START.is_multiple_of(1 << 30) && (START + SIZE) / PAGE <= u32::MAX as usize);
const END: usize = START + SIZE;
// Guarded LA stacks need two spans each, alongside libc arenas and files.
// Keep the larger bound local to LA and retain the current virtual windows.
const CAPACITY: usize = if cfg!(target_arch = "loongarch64") {
    320
} else {
    64
};
// Bound deferred file descriptors across all high VMAs, including fixed
// replacements. Neither architecture allocates file data at reservation.
pub(super) const FILE_BYTES: usize = 128 << 20;

#[derive(Clone, Copy)]
struct Span {
    // Absolute, half-open virtual page numbers.
    first: u32,
    end: u32,
    prot: u8,
    // RV keeps private leaves (including COW data) across PROT_NONE.
    activated: bool,
    shared_file: bool,
    fork_flags: u8,
}

impl Span {
    const EMPTY: Self = Self {
        first: 0,
        end: 0,
        prot: 0,
        activated: false,
        shared_file: false,
        fork_flags: 0,
    };

    fn bytes(self) -> Range<usize> {
        self.first as usize * PAGE..self.end as usize * PAGE
    }
}

#[derive(Clone, Copy)]
pub(super) struct Reservations {
    spans: [Span; CAPACITY],
    len: usize,
}

impl Reservations {
    pub(super) const EMPTY: Self = Self {
        spans: [Span::EMPTY; CAPACITY],
        len: 0,
    };

    #[cfg(any(target_arch = "loongarch64", all(test, not(target_arch = "riscv64"))))]
    pub(super) fn clear(&mut self) {
        self.len = 0;
    }

    pub(super) fn copy_live(&mut self, source: &Self) {
        self.len = 0;
        for &span in source.used() {
            if span.fork_flags & super::madvise::OMIT == 0 {
                self.spans[self.len] = span;
                self.len += 1;
            }
        }
    }

    fn used(&self) -> &[Span] {
        &self.spans[..self.len]
    }

    pub(super) fn all_file_kind(&self, range: &Range<usize>, file: bool) -> bool {
        self.used().iter().all(|s| {
            let bytes = s.bytes();
            range.end <= bytes.start || range.start >= bytes.end || s.shared_file == file
        })
    }

    pub(super) fn covers(&self, range: &Range<usize>) -> bool {
        let mut cursor = range.start;
        for span in self.used() {
            let bytes = span.bytes();
            if cursor < bytes.start {
                break;
            }
            if cursor < bytes.end {
                cursor = bytes.end;
                if cursor >= range.end {
                    return true;
                }
            }
        }
        false
    }

    pub(super) fn prot(&self, addr: usize) -> Option<u8> {
        self.span(addr).map(|s| s.prot)
    }

    pub(super) fn fork_flags(&self, addr: usize) -> u8 {
        self.span(addr).map_or(0, |s| s.fork_flags)
    }

    fn span(&self, addr: usize) -> Option<&Span> {
        if !(START..END).contains(&addr) {
            return None;
        }
        let page = (addr / PAGE) as u32;
        let i = self.used().partition_point(|span| span.end <= page);
        self.used().get(i).filter(|s| s.first <= page)
    }

    pub(super) fn shared_file(&self, addr: usize) -> bool {
        self.span(addr).is_some_and(|s| s.shared_file)
    }

    #[cfg(any(target_arch = "loongarch64", target_arch = "riscv64"))]
    pub(super) fn ranges(&self) -> impl Iterator<Item = (Range<usize>, u8)> + '_ {
        self.used().iter().map(|s| (s.bytes(), s.prot))
    }

    #[cfg(target_arch = "riscv64")]
    pub(super) fn leaves(&self) -> impl Iterator<Item = usize> + '_ {
        self.used()
            .iter()
            .filter(|s| s.activated)
            .flat_map(|s| s.bytes().step_by(PAGE))
    }

    fn push(&mut self, span: Span) -> Result<(), isize> {
        if span.first >= span.end {
            return Ok(());
        }
        if self.len != 0 {
            let prev = &mut self.spans[self.len - 1];
            if prev.end == span.first
                && prev.prot == span.prot
                && prev.activated == span.activated
                && prev.shared_file == span.shared_file
                && prev.fork_flags == span.fork_flags
            {
                prev.end = span.end;
                return Ok(());
            }
        }
        *self.spans.get_mut(self.len).ok_or(ENOMEM)? = span;
        self.len += 1;
        Ok(())
    }

    pub(super) fn first_fit(&self, pages: usize) -> Option<usize> {
        let mut base = START;
        for span in self.used() {
            let range = span.bytes();
            if pages <= (range.start - base) / PAGE {
                return Some(base);
            }
            base = range.end;
        }
        (pages <= (END - base) / PAGE).then_some(base)
    }

    // Stage every split before changing any backing. A hole in mprotect,
    // a collision, or running out of span slots must preserve the old VMA.
    pub(super) fn edit(&self, range: Range<usize>, change: Change) -> Result<Self, isize> {
        if range.start < START || range.end > END || range.is_empty() {
            return Err(ENOMEM);
        }
        let first = (range.start / PAGE) as u32;
        let end = (range.end / PAGE) as u32;
        let mut next = Self::EMPTY;
        let mut covered = first;
        for &s in self.used() {
            next.push(Span {
                end: s.end.min(first),
                ..s
            })?;
            let left = s.first.max(first);
            let right = s.end.min(end);
            if left < right {
                match change {
                    Change::Map {
                        no_replace: true, ..
                    } => return Err(EEXIST),
                    Change::Protect(_) | Change::Advise { .. } => {
                        if left != covered {
                            return Err(ENOMEM);
                        }
                        let mut middle = Span {
                            first: left,
                            end: right,
                            ..s
                        };
                        match change {
                            Change::Protect(prot) => {
                                middle.prot = prot;
                                middle.activated |= prot != 0 && !s.shared_file;
                            }
                            Change::Advise { mask, value } => {
                                middle.fork_flags = (s.fork_flags & !mask) | value;
                            }
                            _ => unreachable!(),
                        }
                        next.push(middle)?;
                        covered = right;
                    }
                    _ => {}
                }
            }
        }
        match change {
            Change::Protect(_) | Change::Advise { .. } if covered != end => return Err(ENOMEM),
            Change::Map {
                prot, shared_file, ..
            } => next.push(Span {
                first,
                end,
                prot,
                activated: prot != 0 && !shared_file,
                shared_file,
                fork_flags: 0,
            })?,
            _ => {}
        }
        for &s in self.used() {
            next.push(Span {
                first: s.first.max(end),
                ..s
            })?;
        }
        if matches!(
            change,
            Change::Map {
                shared_file: true,
                ..
            }
        ) && next
            .used()
            .iter()
            .filter(|s| s.shared_file)
            .map(|s| s.bytes().len())
            .sum::<usize>()
            > FILE_BYTES
        {
            return Err(ENOMEM);
        }
        Ok(next)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Change {
    Map {
        prot: u8,
        no_replace: bool,
        shared_file: bool,
    },
    Protect(u8),
    Advise {
        mask: u8,
        value: u8,
    },
    Unmap,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragmented_table_rejects_splits_and_reuses_trimmed_ranges() {
        let map = Change::Map {
            shared_file: false,
            prot: 0,
            no_replace: true,
        };
        let mut entries = Reservations::EMPTY;
        for i in 0..CAPACITY {
            let start = START + i * PAGE * 4;
            entries = entries.edit(start..start + 3 * PAGE, map).unwrap();
        }
        let middle = START + PAGE..START + 2 * PAGE;
        assert!(matches!(
            entries.edit(middle.clone(), Change::Unmap),
            Err(ENOMEM)
        ));
        assert_eq!(entries.prot(START + PAGE), Some(0));
        assert_eq!(entries.first_fit(1), Some(START + 3 * PAGE));
        assert_eq!(
            entries.first_fit(4),
            Some(START + (4 * CAPACITY - 1) * PAGE)
        );
        entries = entries
            .edit(START..START + 3 * PAGE, Change::Unmap)
            .unwrap();
        assert_eq!(entries.first_fit(4), Some(START));
        entries = entries.edit(START..START + 4 * PAGE, map).unwrap();
        assert_eq!(entries.prot(START + 6 * PAGE), Some(0));
        assert_eq!(entries.len, CAPACITY - 1);
    }

    #[test]
    fn reservations_cannot_cross_window_or_protect_holes() {
        let map = Change::Map {
            shared_file: false,
            prot: 0,
            no_replace: false,
        };
        let entries = Reservations::EMPTY.edit(START..END, map).unwrap();
        assert_eq!(entries.first_fit(1), None);
        assert!(matches!(
            entries.edit(END - PAGE..END + PAGE, map),
            Err(ENOMEM)
        ));
        let entries = entries
            .edit(START + PAGE..END - PAGE, Change::Unmap)
            .unwrap();
        assert!(matches!(
            entries.edit(START..END, Change::Protect(3)),
            Err(ENOMEM)
        ));
        assert_eq!(entries.prot(START + PAGE), None);
        assert_eq!(entries.prot(END - 1), Some(0));
        assert_eq!(entries.prot(END), None);
    }
}

// SPDX-License-Identifier: GPL-3.0-only
//! Linux process break and memory mappings for the two disk-suite kernels.
//! Backends receive page-aligned byte ranges. An allocation or replacement must
//! either install the entire range or leave its prior backing intact.

use core::ops::Range;

#[path = "linux_madvise.rs"]
pub(crate) mod madvise;
#[path = "linux_vm_reservations.rs"]
mod reservations;
use reservations::{Change, Reservations};
#[cfg(target_arch = "loongarch64")]
pub(crate) const RESERVATION_START: usize = reservations::START;
#[cfg(target_arch = "loongarch64")]
pub(crate) const RESERVATION_BYTES: usize = reservations::SIZE;

pub const PAGE: usize = 4096;
const HEAP_PAGES: usize = 256;
// Both disk suites reserve private anonymous mappings before committing frames.
const MMAP_PAGES: usize = if cfg!(target_arch = "riscv64") {
    // RV grows its page metadata on demand. This is a virtual address
    // budget; it reserves neither data frames nor page tables at exec.
    128 * 1024 * 1024 / PAGE
} else if cfg!(target_arch = "loongarch64") {
    48 * 1024 * 1024 / PAGE
} else {
    256
};
pub const ARENA_PAGES: usize = HEAP_PAGES + MMAP_PAGES;
const PAGES: usize = ARENA_PAGES;
const OCCUPIED: u8 = 0x80;
const SHARED: u8 = 0x40;
const PRIVATE_ANON: u8 = 0x20;
#[cfg(target_arch = "riscv64")]
use alloc::vec::Vec;
const RW: u8 = 3;
const EINVAL: isize = -22;
const ENOMEM: isize = -12;
const EEXIST: isize = -17;
const EOPNOTSUPP: isize = -95;
const EOVERFLOW: isize = -75;
pub const MAP_SHARED: usize = 1;
const MAP_PRIVATE: usize = 2;
const MAP_SHARED_VALIDATE: usize = 3;
pub const MAP_FIXED: usize = 0x10;
pub const MAP_ANONYMOUS: usize = 0x20;
pub const MAP_FIXED_NOREPLACE: usize = 0x10_0000;
// Accepted and ignored by Linux; dynamic loaders use it for shared objects.
const MAP_DENYWRITE: usize = 0x0800;
// Thread libraries set this hint on an ordinary mapping and set guard pages with mprotect.
const MAP_STACK: usize = 0x2_0000;
// Private anonymous writes already allocate frames on demand. There is no swap.
const MAP_NORESERVE: usize = 0x4000;
const MAP_POPULATE: usize = 0x8000;
const MAP_NONBLOCK: usize = 0x1_0000;

/// Prefaulting is best effort and must never change the success of mmap.
/// Only private anonymous ranges have this backend support. MAP_NONBLOCK
/// suppresses prefaulting, and PROT_NONE must stay inaccessible.
pub fn populate_private(flags: usize, prot: u8) -> bool {
    prot != 0
        && flags & (3 | MAP_ANONYMOUS | MAP_POPULATE | MAP_NONBLOCK)
            == MAP_PRIVATE | MAP_ANONYMOUS | MAP_POPULATE
}

/// Validate mprotect arguments and round the end up to the last affected page.
pub fn protect_range(addr: usize, length: usize, prot: usize) -> Result<Range<usize>, isize> {
    if !addr.is_multiple_of(PAGE) || prot & !7 != 0 {
        return Err(EINVAL);
    }
    let end = addr
        .checked_add(length)
        .and_then(|end| end.checked_next_multiple_of(PAGE))
        .ok_or(ENOMEM)?;
    Ok(addr..end)
}

/// Validate Linux msync arguments and the complete virtual address range.
pub fn sync_mapped_range(
    [addr, length, flags, ..]: [usize; 6],
    mut mapped: impl FnMut(usize) -> bool,
    locked: impl FnOnce(Range<usize>) -> bool,
) -> isize {
    const MS_ASYNC: u32 = 1;
    const MS_INVALIDATE: u32 = 2;
    const MS_SYNC: u32 = 4;
    let flags = flags as u32;
    if !addr.is_multiple_of(PAGE)
        || flags & !(MS_ASYNC | MS_INVALIDATE | MS_SYNC) != 0
        || flags & (MS_ASYNC | MS_SYNC) == MS_ASYNC | MS_SYNC
    {
        return EINVAL;
    }
    let Some(end) = addr
        .checked_add(length)
        .and_then(|end| end.checked_next_multiple_of(PAGE))
    else {
        return ENOMEM;
    };
    if flags & MS_INVALIDATE != 0 && locked(addr..end) {
        return -16; // EBUSY
    }
    if !(addr..end).step_by(PAGE).all(&mut mapped) {
        return ENOMEM;
    }

    // The VFS shares a RAM file's native backing directly with every mapping.
    // Its only disk-backed mappings are immutable. There is no dirty storage
    // to flush or incoherent alias to invalidate for any of these mappings.
    0
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileMapping {
    pub fd: usize,
    pub offset: usize,
    pub shared: bool,
}

#[cfg_attr(not(target_arch = "riscv64"), derive(Clone, Copy))]
pub struct VmLayout {
    base: usize,
    program_break: usize,
    reservations: Reservations,
    has_omissions: bool,
    // Every mmap page before this cursor is occupied. It equals limit when full.
    first_free: usize,
    limit: usize,
    #[cfg(not(target_arch = "riscv64"))]
    pages: [u8; PAGES],
    // Upper bound for nonzero metadata in the fixed array. Retaining it
    // after munmap is safe: the next fork may copy a few extra zero bytes.
    #[cfg(not(target_arch = "riscv64"))]
    tracked_end: usize,
    #[cfg(target_arch = "riscv64")]
    pages: Vec<u8>,
}

impl VmLayout {
    pub const fn new(base: usize) -> Self {
        assert!(base.is_multiple_of(PAGE) && base <= usize::MAX - PAGES * PAGE);
        Self {
            base,
            program_break: base,
            reservations: Reservations::EMPTY,
            has_omissions: false,
            first_free: HEAP_PAGES,
            limit: PAGES,
            #[cfg(not(target_arch = "riscv64"))]
            pages: [0; PAGES],
            #[cfg(not(target_arch = "riscv64"))]
            tracked_end: 0,
            #[cfg(target_arch = "riscv64")]
            pages: Vec::new(),
        }
    }

    /// Install the available page count before the first mapping of a new image.
    #[cfg(target_arch = "loongarch64")]
    pub fn set_page_limit(&mut self, limit: usize) {
        assert!((HEAP_PAGES..=PAGES).contains(&limit));
        self.limit = limit;
    }

    /// Keep the former low arena for high RV images. Preserve the sparse
    /// window whenever it previously fitted, and never reach the trampoline.
    #[cfg(target_arch = "riscv64")]
    pub fn new_rv(base: usize, trampoline: usize) -> Option<Self> {
        const MIN: usize = HEAP_PAGES + (64 << 20) / PAGE;
        let room = trampoline.checked_sub(base)? / PAGE;
        if room < MIN {
            return None;
        }
        let mut layout = Self::new(base);
        layout.limit = PAGES.min(room);
        let before_sparse = reservations::START.saturating_sub(base) / PAGE;
        if before_sparse >= MIN {
            layout.limit = layout.limit.min(before_sparse);
        }
        Some(layout)
    }

    #[cfg(target_arch = "riscv64")]
    pub fn arena_end(&self) -> usize {
        self.base + self.limit * PAGE
    }

    /// An unused process slot owns no live mappings. Clearing only the
    /// initialized prefix maintains a zero tail for the next occupant.
    #[cfg(any(target_arch = "loongarch64", all(test, not(target_arch = "riscv64"))))]
    pub fn clear_slot(&mut self) {
        self.pages[..self.tracked_end].fill(0);
        self.tracked_end = 0;
        self.program_break = self.base;
        self.first_free = HEAP_PAGES;
        self.limit = PAGES;
        self.reservations.clear();
        self.has_omissions = false;
    }

    #[cfg(any(target_arch = "loongarch64", all(test, not(target_arch = "riscv64"))))]
    pub fn fork_into(&self, child: &mut Self) {
        let end = self.tracked_end;
        if child.tracked_end > end {
            child.pages[end..child.tracked_end].fill(0);
        }
        child.pages[..end].copy_from_slice(&self.pages[..end]);
        child.tracked_end = end;
        child.base = self.base;
        child.program_break = self.program_break;
        child.first_free = self.first_free;
        child.limit = self.limit;
        child.reservations.copy_live(&self.reservations);
        child.has_omissions = self.has_omissions;
        child.omit_child_pages(end);
    }

    // Dense file mappings never support WIPEONFORK. A child can therefore
    // inherit their backing references in bulk unless DONTFORK was used.
    #[cfg(target_arch = "loongarch64")]
    pub(crate) fn can_inherit_dense_files(&self) -> bool {
        !self.has_omissions
    }

    fn ensure_metadata(&mut self, end: usize) -> Result<(), isize> {
        debug_assert!(end <= self.limit);
        #[cfg(not(target_arch = "riscv64"))]
        {
            self.tracked_end = self.tracked_end.max(end);
        }
        #[cfg(target_arch = "riscv64")]
        if end > self.pages.len() {
            // Small consecutive mappings must not copy the whole bitmap
            // on every extension. Fall back to the minimum under pressure.
            let extra = end - self.pages.len();
            self.pages
                .try_reserve(extra)
                .or_else(|_| self.pages.try_reserve_exact(extra))
                .map_err(|_| ENOMEM)?;
            self.pages.resize(end, 0);
        }
        Ok(())
    }

    #[cfg(target_arch = "riscv64")]
    pub fn try_fork(&self) -> Result<Self, isize> {
        let mut child = Self::new(self.base);
        child.limit = self.limit;
        child.ensure_metadata(self.pages.len())?;
        child.pages.copy_from_slice(&self.pages);
        child.program_break = self.program_break;
        child.reservations.copy_live(&self.reservations);
        child.first_free = self.first_free;
        child.has_omissions = self.has_omissions;
        child.omit_child_pages(self.pages.len());
        Ok(child)
    }

    #[cfg(target_arch = "riscv64")]
    pub fn private_anon_addresses(&self) -> impl Iterator<Item = usize> + '_ {
        self.pages
            .iter()
            .enumerate()
            .filter_map(|(index, flags)| {
                (flags & PRIVATE_ANON != 0).then_some(self.base + index * PAGE)
            })
            .chain(self.reservations.leaves())
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) fn reserved_ranges(&self) -> impl Iterator<Item = (Range<usize>, u8)> + '_ {
        self.reservations.ranges()
    }

    fn can_reserve(&self) -> bool {
        self.base + self.limit * PAGE <= reservations::START
    }

    pub fn base(&self) -> usize {
        self.base
    }

    pub fn page_prot(&self, addr: usize) -> Option<u8> {
        if addr >= reservations::START && self.can_reserve() {
            return self.reservations.prot(addr);
        }
        let page = *self.pages.get(addr.checked_sub(self.base())? / PAGE)?;
        (page & OCCUPIED != 0).then_some(page & 7)
    }

    pub fn page_shared(&self, addr: usize) -> bool {
        if addr >= reservations::START && self.can_reserve() {
            return self.reservations.shared_file(addr);
        }
        addr.checked_sub(self.base())
            .and_then(|off| self.pages.get(off / PAGE))
            .is_some_and(|page| page & SHARED != 0)
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) fn mapped_pages(&self) -> impl Iterator<Item = (usize, u8, bool, bool)> + '_ {
        self.pages[..self.pages.len().min(self.limit)]
            .iter()
            .enumerate()
            .filter(|&(_, &flags)| flags & OCCUPIED != 0)
            .map(|(index, &flags)| {
                (
                    self.base + index * PAGE,
                    flags & 7,
                    flags & SHARED != 0,
                    index < HEAP_PAGES,
                )
            })
    }

    /// Linux returns the old break on failure. Growth within the current page
    /// changes the byte-granular break without discarding live bytes there.
    pub fn brk(
        &mut self,
        want: usize,
        change: impl FnOnce(Range<usize>, Option<u8>) -> Result<(), isize>,
    ) -> usize {
        let old = self.program_break;
        if want < self.base || want > self.base + HEAP_PAGES * PAGE {
            return old;
        }
        let old_end = (old - self.base).div_ceil(PAGE);
        let new_end = (want - self.base).div_ceil(PAGE);
        if new_end != old_end {
            let pages = old_end.min(new_end)..old_end.max(new_end);
            let range = self.base + pages.start * PAGE..self.base + pages.end * PAGE;
            let grow = new_end > old_end;
            if self.ensure_metadata(pages.end).is_err()
                || change(range, grow.then_some(RW)).is_err()
            {
                return old;
            }
            self.pages[pages].fill(if grow {
                OCCUPIED | PRIVATE_ANON | RW
            } else {
                0
            });
        }
        self.program_break = want;
        want
    }

    fn map_sparse(
        &mut self,
        args: [usize; 6],
        count: usize,
        map: impl FnOnce(Range<usize>, u8, Option<FileMapping>) -> Result<(), isize>,
    ) -> isize {
        let [addr, _, prot, flags, fd, offset] = args;
        let shared_file = flags & MAP_ANONYMOUS == 0;
        let file = if shared_file {
            if count > reservations::FILE_BYTES / PAGE {
                return ENOMEM;
            }
            if offset.checked_add(count * PAGE).is_none() {
                return EOVERFLOW;
            }
            Some(FileMapping {
                fd,
                offset,
                shared: true,
            })
        } else {
            None
        };
        let fixed = flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0;
        let Some(start) = (if fixed {
            Some(addr)
        } else {
            self.reservations.first_fit(count)
        }) else {
            return ENOMEM;
        };
        let Some(end) = count.checked_mul(PAGE).and_then(|n| start.checked_add(n)) else {
            return ENOMEM;
        };
        let change = Change::Map {
            shared_file,
            prot: prot as u8,
            no_replace: flags & MAP_FIXED_NOREPLACE != 0,
        };
        let next = match self.reservations.edit(start..end, change) {
            Ok(next) => next,
            Err(e) => return e,
        };
        // Even PROT_NONE files must validate and retain their open description.
        // Only a fresh inaccessible anonymous range can skip the backend.
        if (fixed || prot != 0 || shared_file)
            && let Err(e) = map(start..end, prot as u8, file)
        {
            return e;
        }
        self.reservations = next;
        start as isize
    }

    /// Only a fixed private anonymous mapping can replace committed brk
    /// pages. Keep hints and automatic placement outside the heap.
    pub fn mmap(
        &mut self,
        args: [usize; 6],
        map: impl FnOnce(Range<usize>, u8, Option<FileMapping>) -> Result<(), isize>,
    ) -> isize {
        let [addr, length, prot, flags, fd, offset] = args;
        if length == 0 || !offset.is_multiple_of(PAGE) || prot & !7 != 0 {
            return EINVAL;
        }
        let shared = match flags & 3 {
            MAP_SHARED => true,
            MAP_SHARED_VALIDATE if flags & MAP_ANONYMOUS == 0 => true,
            MAP_PRIVATE => false,
            _ => return EINVAL,
        };
        let private_anon = !shared && flags & MAP_ANONYMOUS != 0;
        let supported = 3
            | MAP_ANONYMOUS
            | MAP_FIXED
            | MAP_FIXED_NOREPLACE
            | MAP_DENYWRITE
            | MAP_STACK
            | if private_anon {
                MAP_NORESERVE | MAP_POPULATE | MAP_NONBLOCK
            } else {
                0
            };
        if flags & !supported != 0 {
            return EOPNOTSUPP;
        }
        let fixed = flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0;
        if fixed && !addr.is_multiple_of(PAGE) {
            return EINVAL;
        }
        let count = length.div_ceil(PAGE);
        // Read-only private mappings can use sparse zero backing when
        // the normal arena is fragmented or full. Guarded pthread stacks
        // can reserve an inaccessible range the same way, then activate
        // only their working pages. LA also faults private allocator pages
        // on demand. Prefer ordinary holes and preserve stack placement.
        let sparse = private_anon && self.can_reserve();
        // Some libcs reserve a guard and a stack without MAP_STACK.
        let large_guard = addr == 0 && prot == 0 && count >= HEAP_PAGES;
        let fallback = sparse
            && !fixed
            && flags & MAP_DENYWRITE == 0
            && ((prot == 1 && flags & MAP_STACK == 0)
                || (prot == 0 && flags & MAP_STACK != 0)
                || large_guard
                || (cfg!(target_arch = "loongarch64")
                    && addr == 0
                    && prot == usize::from(RW)
                    && flags == (MAP_PRIVATE | MAP_ANONYMOUS)));
        let capacity = self.limit - HEAP_PAGES;
        // Prefer ordinary holes for small shared files. An oversized file,
        // or one with no contiguous hole below, can use the same bounded
        // file reservation. Fixed requests must never move to another address.
        let sparse_file = shared && flags & MAP_ANONYMOUS == 0 && self.can_reserve();
        if ((sparse || sparse_file) && fixed && addr >= reservations::START)
            || (sparse_file && !fixed && count > capacity)
            || (sparse && !fixed && prot == 0 && count >= capacity)
            || (fallback && count > capacity)
        {
            return self.map_sparse(args, count, map);
        }
        if count > capacity {
            return ENOMEM;
        }
        let file = if flags & MAP_ANONYMOUS != 0 {
            None
        } else {
            if offset.checked_add(count * PAGE).is_none() {
                return EOVERFLOW;
            }
            Some(FileMapping { fd, offset, shared })
        };
        let hint = addr
            .checked_sub(self.base)
            .map(|off| off / PAGE)
            .filter(|&page| {
                (HEAP_PAGES..=self.limit - count).contains(&page)
                    || (fixed
                        && private_anon
                        && page + count <= (self.program_break - self.base).div_ceil(PAGE))
            });
        let available = |page: usize| {
            self.pages
                .get(page..)
                .unwrap_or(&[])
                .iter()
                .take(count)
                .all(|&p| p == 0)
        };
        let start = if fixed {
            let Some(page) = hint else {
                return ENOMEM;
            };
            if flags & MAP_FIXED_NOREPLACE != 0 && !available(page) {
                return EEXIST;
            }
            page
        } else if let Some(page) = hint.filter(|&p| available(p)) {
            page
        } else {
            let mut run = 0;
            let mut start = None;
            for i in self.first_free..self.limit {
                run = if self.pages.get(i).copied().unwrap_or(0) == 0 {
                    run + 1
                } else {
                    0
                };
                if run == count {
                    start = Some(i + 1 - count);
                    break;
                }
            }
            let Some(page) = start else {
                if fallback || sparse_file {
                    return self.map_sparse(args, count, map);
                }
                return ENOMEM;
            };
            page
        };
        // Ordinary RW allocations cannot spill on RV, so prefer high
        // reservations for large guards. LA can spill RW pages and keeps
        // half the low arena free. Keep the low hole if the high table fills.
        let remaining = self.limit - start - count;
        let prefer_high = if large_guard {
            cfg!(target_arch = "riscv64") || remaining < capacity / 2
        } else {
            remaining < count.min((1 << 20) / PAGE)
        };
        if fallback && prot == 0 && addr == 0 && prefer_high {
            // Fresh non-fixed PROT_NONE reservations never install a leaf.
            let high = self.map_sparse(args, count, |_, _, _| Err(ENOMEM));
            if high >= 0 {
                return high;
            }
        }
        // 先给区间元数据预留容量，再请求架构后端建立映射。后端返回成功后
        // 才标记已占用的页并更新搜索起点，失败不能凭空占掉一个地址区间。
        if let Err(error) = self.ensure_metadata(start + count) {
            return error;
        }
        let address = self.base + start * PAGE;
        if let Err(errno) = map(address..address + count * PAGE, prot as u8, file) {
            return errno;
        }
        self.pages[start..start + count].fill(
            OCCUPIED
                | prot as u8
                | if shared {
                    SHARED
                } else if file.is_none() {
                    PRIVATE_ANON
                } else {
                    0
                },
        );
        let end = start + count;
        if (start..end).contains(&self.first_free) {
            // Fixed or hinted mappings may already occupy the pages after end.
            let tracked_end = self.pages.len().min(self.limit);
            let following = &self.pages[end..tracked_end];
            self.first_free = end
                + following
                    .iter()
                    .position(|&page| page == 0)
                    .unwrap_or(following.len());
        }
        address as isize
    }

    /// 改变保护属性时，软件区间表与架构页表必须描述同一结果。
    /// 预留区先生成候选布局，后端成功后才发布。失败时旧布局仍用于后续查询。
    /// Change access on whole pages while retaining their reservation and sharing.
    /// The backend must keep backing and contents intact and reject any request
    /// exceeding the file mapping's original access before changing any leaf.
    pub fn mprotect(
        &mut self,
        addr: usize,
        length: usize,
        prot: usize,
        protect: impl FnOnce(Range<usize>, u8) -> Result<(), isize>,
    ) -> isize {
        let range = match protect_range(addr, length, prot) {
            Ok(range) => range,
            Err(errno) => return errno,
        };
        if range.is_empty() {
            return 0;
        }
        if addr >= reservations::START && self.can_reserve() {
            let next = match self
                .reservations
                .edit(range.clone(), Change::Protect(prot as u8))
            {
                Ok(next) => next,
                Err(e) => return e,
            };
            if let Err(e) = protect(range, prot as u8) {
                return e;
            }
            self.reservations = next;
            return 0;
        }
        let Some(offset) = addr.checked_sub(self.base) else {
            return ENOMEM;
        };
        let start = offset / PAGE;
        let count = range.len() / PAGE;
        if start >= self.limit || count > self.limit - start {
            return ENOMEM;
        }
        let Some(entries) = self.pages.get_mut(start..start + count) else {
            return ENOMEM;
        };
        if entries.iter().any(|page| page & OCCUPIED == 0) {
            return ENOMEM;
        }
        let prot = prot as u8;
        if let Err(errno) = protect(range, prot) {
            return errno;
        }
        for page in entries {
            *page = (*page & !7) | prot;
        }
        0
    }

    /// Within the managed arena, holes are allowed and both ends may split
    /// existing mappings. munmap never lowers the program break.
    pub fn munmap(
        &mut self,
        addr: usize,
        length: usize,
        unmap: impl FnOnce(Range<usize>),
    ) -> isize {
        if length == 0 || !addr.is_multiple_of(PAGE) {
            return EINVAL;
        }
        if addr >= reservations::START && self.can_reserve() {
            let Ok(range) = protect_range(addr, length, 0) else {
                return EINVAL;
            };
            let next = match self.reservations.edit(range.clone(), Change::Unmap) {
                Ok(next) => next,
                Err(e) => return e,
            };
            unmap(range);
            self.reservations = next;
            return 0;
        }
        let Some(offset) = addr.checked_sub(self.base) else {
            return EINVAL;
        };
        let start = offset / PAGE;
        let count = length.div_ceil(PAGE);
        if start >= self.limit || count > self.limit - start {
            return EINVAL;
        }
        unmap(addr..addr + count * PAGE);
        let end = (start + count).min(self.pages.len());
        if start < end {
            self.pages[start..end].fill(0);
            let first_mmap_page = start.max(HEAP_PAGES);
            if first_mmap_page < end {
                self.first_free = self.first_free.min(first_mmap_page);
            }
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const BASE: usize = 0x0040_0000;
    #[test]
    #[cfg(not(target_arch = "riscv64"))]
    fn fork_reused_slot_discards_old_high_pages_and_sparse_spans() {
        let mut child = VmLayout::new(BASE);
        let mut parent = VmLayout::new(BASE);
        let mut flags = MAP_ANONYMOUS | MAP_PRIVATE;
        let high = BASE + (PAGES - 1) * PAGE;
        let guard = [0, 64 << 20, 0, flags, usize::MAX, 0];
        flags |= MAP_FIXED;
        let at = |vm: &mut VmLayout, addr: usize| {
            let result = vm.mmap([addr, PAGE, 3, flags, usize::MAX, 0], |_, _, _| Ok(()));
            assert_eq!(result, addr as isize);
        };
        at(&mut child, high);
        let empty = child.mmap(guard, |_, _, _| panic!());
        assert!(empty > 0);
        let low = BASE + HEAP_PAGES * PAGE;
        at(&mut parent, low);
        parent.fork_into(&mut child);
        assert_eq!(child.page_prot(low), Some(3));
        assert_eq!(child.page_prot(high), None);
        assert_eq!(child.page_prot(empty as usize), None);
        at(&mut parent, high);
        assert_eq!(parent.mmap(guard, |_, _, _| panic!()), empty);
        parent.fork_into(&mut child);
        parent.clear_slot();
        assert_eq!(child.page_prot(high), Some(3));
        assert_eq!(child.page_prot(empty as usize), Some(0));
        assert_eq!(parent.page_prot(low), None);
        assert_eq!(parent.page_prot(high), None);
        assert_eq!(parent.page_prot(empty as usize), None);
        child.clear_slot();
        assert_eq!(child.page_prot(high), None);
        assert_eq!(child.page_prot(empty as usize), None);
    }
    fn args(addr: usize, len: usize, flags: usize) -> [usize; 6] {
        [addr, len, 3, flags | MAP_ANONYMOUS, usize::MAX, 0]
    }

    #[test]
    fn private_population_preserves_protection_and_checks_other_flags() {
        let mut vm = VmLayout::new(BASE);
        let flags = MAP_PRIVATE | MAP_ANONYMOUS | MAP_POPULATE;
        let mut request = [0, 2 * PAGE - 1, 1, flags, usize::MAX, 0];
        let a = vm.mmap(request, |range, prot, file| {
            assert_eq!(range.len(), 2 * PAGE);
            assert_eq!(prot, 1);
            assert!(file.is_none());
            Ok(())
        });
        assert!(a > 0);
        assert_eq!(vm.page_prot(a as usize + PAGE), Some(1));
        assert!(populate_private(flags, 1));
        assert!(populate_private(flags | MAP_NORESERVE, 3));
        assert!(!populate_private(flags, 0));
        assert!(!populate_private(flags | MAP_NONBLOCK, 3));
        request[3] |= MAP_NONBLOCK;
        assert!(vm.mmap(request, |_, _, _| Ok(())) > a);
        for unsupported in [
            MAP_PRIVATE | MAP_POPULATE,
            MAP_SHARED | MAP_ANONYMOUS | MAP_POPULATE,
            flags | 0x400,
        ] {
            request[3] = unsupported;
            assert_eq!(vm.mmap(request, |_, _, _| panic!()), EOPNOTSUPP);
        }
    }

    #[test]
    fn large_shared_file_keeps_offset_rights_and_separate_fork_state() {
        let mut vm = VmLayout::new(BASE);
        let len = 100 << 20;
        let request = [0, len, 0, MAP_SHARED, 9, 7 * PAGE];
        let start = reservations::START;
        assert_eq!(vm.mmap(request, |_, _, _| Err(-9)), -9);
        assert_eq!(vm.page_prot(start), None);
        assert_eq!(
            vm.mmap(request, |range, prot, mapping| {
                assert_eq!(range, start..start + len);
                assert_eq!(prot, 0);
                assert_eq!(
                    mapping,
                    Some(FileMapping {
                        fd: 9,
                        offset: 7 * PAGE,
                        shared: true
                    })
                );
                Ok(())
            }),
            start as isize
        );
        assert_eq!(vm.page_prot(start + len - 1), Some(0));
        assert!(vm.page_shared(start + len - 1));
        assert_eq!(vm.mprotect(start, len, 3, |_, _| Err(-13)), -13);
        assert_eq!(vm.page_prot(start), Some(0));
        assert_eq!(vm.mprotect(start, len, 3, |_, _| Ok(())), 0);
        assert_eq!(
            vm.mmap(
                [start, PAGE, 1, MAP_SHARED | MAP_FIXED_NOREPLACE, 8, 0],
                |_, _, _| panic!()
            ),
            EEXIST
        );
        let mut child = VmLayout::new(BASE);
        vm.fork_into(&mut child);
        assert_eq!(child.munmap(start + PAGE, PAGE, |_| {}), 0);
        assert!(!child.page_shared(start + PAGE));
        assert_eq!(child.mprotect(start, len, 1, |_, _| panic!()), ENOMEM);
        assert!(vm.page_shared(start + PAGE));
        assert_eq!(
            child.mmap(
                args(start + PAGE, PAGE, MAP_PRIVATE | MAP_FIXED),
                |_, _, _| Ok(())
            ),
            (start + PAGE) as isize
        );
        assert!(!child.page_shared(start + PAGE));
        assert!(child.page_shared(start + 2 * PAGE));
        child.clear_slot();
        assert_eq!(child.page_prot(start), None);
        assert_eq!(vm.page_prot(start), Some(3));
    }

    #[test]
    fn sparse_file_budget_tracks_live_bytes_including_fixed_replacements() {
        let mut vm = VmLayout::new(BASE);
        let start = reservations::START;
        let len = reservations::FILE_BYTES;
        let req = [0, len, 3, MAP_SHARED_VALIDATE, 7, 0];
        let mut bad = req;
        bad[5] = usize::MAX & !(PAGE - 1);
        assert_eq!(vm.mmap(bad, |_, _, _| panic!()), EOVERFLOW);
        assert_eq!(vm.mmap(req, |_, _, _| Ok(())), start as isize);
        let mut fixed = [start + len, PAGE, 1, MAP_FIXED | MAP_SHARED, 8, 0];
        assert_eq!(vm.mmap(fixed, |_, _, _| panic!()), ENOMEM);
        fixed[0] -= PAGE;
        assert_eq!(vm.mmap(fixed, |_, _, _| Err(-9)), -9);
        assert_eq!(vm.page_prot(fixed[0]), Some(3));
        assert_eq!(vm.mmap(fixed, |_, _, _| Ok(())), fixed[0] as isize);
        assert_eq!(vm.munmap(start, PAGE, |_| {}), 0);
        fixed[0] += PAGE;
        assert_eq!(vm.mmap(fixed, |_, _, _| Ok(())), fixed[0] as isize);
        assert_eq!(vm.munmap(start, len + PAGE, |_| {}), 0);
        assert_eq!(vm.mmap(req, |_, _, _| Ok(())), start as isize);
    }

    #[test]
    fn large_anonymous_reservations_trim_protect_and_rollback() {
        let mut vm = VmLayout::new(BASE);
        let len = 128 << 20;
        let flags = MAP_ANONYMOUS | MAP_PRIVATE | MAP_NORESERVE;
        let addr = vm.mmap([0, len, 0, flags, usize::MAX, 0], |_, _, _| Ok(()));
        assert!(addr > 0, "reservation failed: {addr}");
        let a = addr as usize;
        assert_eq!(vm.page_prot(a + len - 1), Some(0));
        assert_eq!(vm.munmap(a + len / 2, len / 2, |_| {}), 0);
        assert_eq!(vm.page_prot(a + len / 2), None);
        assert_eq!(vm.mprotect(a, 2 * PAGE, 3, |_, _| Err(ENOMEM)), ENOMEM);
        assert_eq!(vm.page_prot(a), Some(0));
        assert_eq!(vm.mprotect(a, 2 * PAGE, 3, |_, _| Ok(())), 0);
        assert_eq!(vm.page_prot(a + PAGE), Some(3));
        assert_eq!(vm.page_prot(a + 2 * PAGE), Some(0));
        assert_eq!(
            vm.mmap(
                args(a, PAGE, MAP_PRIVATE | MAP_FIXED_NOREPLACE),
                |_, _, _| panic!()
            ),
            EEXIST
        );
        assert_eq!(
            vm.mmap(args(a, PAGE, MAP_PRIVATE | MAP_FIXED), |_, _, _| Err(
                ENOMEM
            )),
            ENOMEM
        );
        assert_eq!(vm.page_prot(a), Some(3));
        assert_eq!(vm.munmap(a + PAGE, PAGE, |_| {}), 0);
        assert_eq!(vm.mprotect(a, 3 * PAGE, 1, |_, _| panic!()), ENOMEM);
        assert_eq!(vm.page_prot(a), Some(3));
        assert_eq!(vm.munmap(a, len, |_| {}), 0);
        assert_eq!(vm.mmap([0, len, 0, flags, 0, 0], |_, _, _| Ok(())), addr);
        assert_eq!(
            vm.mmap([0, usize::MAX, 0, flags, 0, 0], |_, _, _| panic!()),
            ENOMEM
        );
    }

    #[test]
    fn break_is_byte_granular_and_allocation_failure_is_atomic() {
        let mut vm = VmLayout::new(BASE);
        assert_eq!(vm.brk(0, |_, _| panic!()), BASE);
        assert_eq!(
            vm.brk(BASE + 64, |r, p| {
                assert_eq!((r, p), (BASE..BASE + PAGE, Some(RW)));
                Ok(())
            }),
            BASE + 64
        );
        assert_eq!(vm.brk(BASE + 128, |_, _| panic!()), BASE + 128);
        assert_eq!(vm.brk(BASE + PAGE + 1, |_, _| Err(ENOMEM)), BASE + 128);
        assert_eq!(vm.page_prot(BASE + PAGE), None);
        assert_eq!(
            vm.brk(BASE, |r, p| {
                assert_eq!((r, p), (BASE..BASE + PAGE, None));
                Ok(())
            }),
            BASE
        );
    }

    #[test]
    fn fixed_private_guard_can_only_replace_existing_heap_pages() {
        let mut vm = VmLayout::new(BASE);
        let mut guard = args(BASE, PAGE, MAP_PRIVATE | MAP_FIXED);
        guard[2] = 0;
        assert_eq!(vm.mmap(guard, |_, _, _| panic!()), ENOMEM);
        let end = BASE + 2 * PAGE;
        assert_eq!(vm.brk(end, |_, _| Ok(())), end);
        let occupied = args(BASE, PAGE, MAP_PRIVATE | MAP_FIXED_NOREPLACE);
        assert_eq!(vm.mmap(occupied, |_, _, _| panic!()), EEXIST);
        assert_eq!(vm.mmap(guard, |_, _, _| Err(ENOMEM)), ENOMEM);
        assert_eq!(vm.page_prot(BASE), Some(RW));
        assert_eq!(
            vm.mmap(guard, |r, prot, file| {
                assert_eq!(r, BASE..BASE + PAGE);
                assert!(prot == 0 && file.is_none());
                Ok(())
            }),
            BASE as isize
        );
        assert_eq!(vm.page_prot(BASE), Some(0));
        assert_eq!(vm.page_prot(BASE + PAGE), Some(RW));
        assert_eq!(vm.brk(0, |_, _| panic!()), end);
        guard[0] = end;
        assert_eq!(vm.mmap(guard, |_, _, _| panic!()), ENOMEM);
        let hint = args(BASE, PAGE, MAP_PRIVATE);
        assert_eq!(
            vm.mmap(hint, |_, _, _| Ok(())),
            (BASE + HEAP_PAGES * PAGE) as isize
        );
    }

    #[test]
    fn mmap_window_ends_at_the_arena_limit_and_can_be_reused() {
        let mut vm = VmLayout::new(BASE);
        let start = BASE + HEAP_PAGES * PAGE;
        let end = BASE + ARENA_PAGES * PAGE;
        let length = end - start;
        let heap_end = vm.brk(start, |_, _| Ok(()));
        assert_eq!(heap_end, start);
        assert_eq!(
            vm.mmap(args(0, length + 1, MAP_PRIVATE), |_, _, _| panic!()),
            ENOMEM
        );
        assert_eq!(
            vm.mmap(args(0, length, MAP_PRIVATE), |range, _, _| {
                assert_eq!(range, start..end);
                Ok(())
            }),
            start as isize
        );
        assert_eq!(
            vm.mmap(args(0, PAGE, MAP_PRIVATE), |_, _, _| panic!()),
            ENOMEM
        );
        assert_eq!(vm.munmap(end - PAGE, PAGE, |_| {}), 0);
        assert_eq!(
            vm.mmap(args(0, PAGE, MAP_PRIVATE), |_, _, _| Ok(())),
            (end - PAGE) as isize
        );
        assert_eq!(vm.page_prot(start - PAGE), Some(RW));
        assert_eq!(vm.page_prot(end), None);
    }

    #[test]
    fn fragmented_shared_files_spill_without_replacing_low_pages() {
        let mut vm = VmLayout::new(BASE);
        let low = BASE + HEAP_PAGES * PAGE;
        let high = reservations::START;
        let whole = args(0, MMAP_PAGES * PAGE, MAP_PRIVATE);
        assert_eq!(vm.mmap(whole, |_, _, _| Ok(())), low as isize);
        for page in [0, 2] {
            assert_eq!(vm.munmap(low + page * PAGE, PAGE, |_| {}), 0);
        }
        let request = [0, 2 * PAGE, 3, MAP_SHARED, 7, PAGE];
        assert_eq!(vm.mmap(request, |_, _, _| Err(-9)), -9);
        assert_eq!(vm.page_prot(high), None);
        let mut fixed = request;
        fixed[0] = low;
        fixed[3] |= MAP_FIXED_NOREPLACE;
        assert_eq!(vm.mmap(fixed, |_, _, _| panic!()), EEXIST);
        assert_eq!(
            vm.mmap(request, |range, prot, file| {
                assert_eq!(range, high..high + 2 * PAGE);
                assert_eq!(prot, RW);
                assert_eq!(
                    file,
                    Some(FileMapping {
                        fd: 7,
                        offset: PAGE,
                        shared: true
                    })
                );
                Ok(())
            }),
            high as isize
        );
        assert!(vm.page_shared(high + PAGE));
        assert_eq!(vm.page_prot(low + PAGE), Some(RW));
        assert_eq!(vm.munmap(high, 2 * PAGE, |_| {}), 0);
        assert_eq!(vm.page_prot(high), None);
        assert_eq!(vm.munmap(low + PAGE, PAGE, |_| {}), 0);
        assert_eq!(vm.mmap(request, |_, _, _| Ok(())), low as isize);
    }

    #[test]
    fn sparse_fallback_is_transactional_and_keeps_normal_holes_first() {
        let mut vm = VmLayout::new(BASE);
        let low = BASE + HEAP_PAGES * PAGE;
        let high = reservations::START;
        let fill = args(0, MMAP_PAGES * PAGE, MAP_PRIVATE);
        assert_eq!(vm.mmap(fill, |_, _, _| Ok(())), low as isize);
        let read = [0, PAGE, 1, MAP_PRIVATE | MAP_ANONYMOUS, usize::MAX, 0];
        assert_eq!(vm.mmap(read, |_, _, _| Err(-5)), -5);
        assert_eq!(vm.page_prot(high), None);
        for flags in [MAP_SHARED | MAP_ANONYMOUS, MAP_PRIVATE] {
            assert_eq!(
                vm.mmap([0, PAGE, 1, flags, 3, 0], |_, _, _| panic!()),
                ENOMEM
            );
        }
        assert_eq!(
            vm.mmap(
                args(low, PAGE, MAP_PRIVATE | MAP_FIXED_NOREPLACE | MAP_STACK),
                |_, _, _| panic!()
            ),
            EEXIST
        );
        assert_eq!(
            vm.mmap(read, |r, p, f| {
                assert_eq!(r, high..high + PAGE);
                assert!(p == 1 && f.is_none());
                Ok(())
            }),
            high as isize
        );
        assert_eq!(vm.page_prot(high), Some(1));
        assert_eq!(vm.munmap(low, PAGE, |_| {}), 0);
        assert_eq!(vm.mmap(read, |_, _, _| Ok(())), low as isize);
        assert_eq!(vm.munmap(high, PAGE, |_| {}), 0);
        for flag in [MAP_STACK, MAP_DENYWRITE] {
            let mut reserved = read;
            reserved[3] |= flag;
            assert_eq!(vm.mmap(reserved, |_, _, _| panic!()), ENOMEM);
        }
        for prot in [0, 3, 5] {
            let mut reserved = read;
            reserved[2] = prot;
            assert_eq!(vm.mmap(reserved, |_, _, _| panic!()), ENOMEM);
        }
        let mut huge = read;
        huge[1] = reservations::SIZE + 1;
        assert_eq!(vm.mmap(huge, |_, _, _| panic!()), ENOMEM);
    }

    #[test]
    fn guarded_stack_leaves_space_for_late_file_mappings() {
        let mut vm = VmLayout::new(BASE);
        let fill = args(0, (MMAP_PAGES - 4) * PAGE, MAP_PRIVATE);
        assert!(vm.mmap(fill, |_, _, _| Ok(())) > 0);
        let flags = MAP_ANONYMOUS | MAP_PRIVATE | MAP_STACK;
        let stack = [0, 4 * PAGE, 0, flags, usize::MAX, 0];
        assert_eq!(
            vm.mmap(stack, |_, _, _| panic!()),
            reservations::START as isize
        );
        let file = [0, 4 * PAGE, 5, MAP_PRIVATE, 7, 0];
        let mapped = vm.mmap(file, |_, prot, src| {
            assert_eq!(prot, 5);
            assert_eq!(src.unwrap().fd, 7);
            Ok(())
        });
        assert_eq!(mapped, (BASE + (PAGES - 4) * PAGE) as isize);
    }

    #[test]
    fn guarded_stack_can_overflow_the_ordinary_arena_and_be_recycled() {
        let mut vm = VmLayout::new(BASE);
        let fill = args(0, MMAP_PAGES * PAGE, MAP_PRIVATE);
        assert!(vm.mmap(fill, |_, _, _| Ok(())) > 0);
        let flags = MAP_ANONYMOUS | MAP_PRIVATE | MAP_STACK;
        let req = [0, 4 * PAGE, 0, flags, usize::MAX, 0];
        let high = reservations::START;
        for _ in 0..2 {
            assert_eq!(vm.mmap(req, |_, _, _| panic!()), high as isize);
            assert_eq!(vm.page_prot(high + PAGE), Some(0));
            assert_eq!(
                vm.mprotect(high + PAGE, 3 * PAGE, 3, |_, _| Err(ENOMEM)),
                ENOMEM
            );
            assert_eq!(vm.page_prot(high + PAGE), Some(0));
            assert_eq!(vm.mprotect(high + PAGE, 3 * PAGE, 3, |_, _| Ok(())), 0);
            assert_eq!(vm.page_prot(high), Some(0));
            assert_eq!(vm.page_prot(high + PAGE), Some(3));
            assert_eq!(vm.munmap(high, 4 * PAGE, |_| {}), 0);
            assert_eq!(vm.page_prot(high + PAGE), None);
        }
    }

    #[test]
    fn file_request_preserves_descriptor_offset_and_previous_mapping_on_failure() {
        let mut vm = VmLayout::new(BASE);
        let req = [0, PAGE + 1, 3, MAP_SHARED, 7, 2 * PAGE];
        let addr = vm.mmap(req, |range, prot, file| {
            assert_eq!(range.len(), 2 * PAGE);
            assert_eq!(prot, 3);
            assert_eq!(
                file,
                Some(FileMapping {
                    fd: 7,
                    offset: 2 * PAGE,
                    shared: true,
                })
            );
            Ok(())
        }) as usize;
        assert!(vm.page_shared(addr + PAGE));
        assert_eq!(
            vm.mmap(
                [addr, PAGE, 1, MAP_SHARED | MAP_FIXED, 8, 0],
                |_, _, _| Err(-9)
            ),
            -9
        );
        assert_eq!(vm.page_prot(addr), Some(3));
        let flags = MAP_PRIVATE | MAP_FIXED | MAP_DENYWRITE;
        assert_eq!(
            vm.mmap([addr, PAGE, 3, flags, 7, PAGE], |_, _, file| {
                assert_eq!(
                    file,
                    Some(FileMapping {
                        fd: 7,
                        offset: PAGE,
                        shared: false,
                    })
                );
                Ok(())
            }),
            addr as isize
        );
        assert!(!vm.page_shared(addr));
        assert!(vm.page_shared(addr + PAGE));
        assert_eq!(
            vm.mmap([0, PAGE, 1, MAP_SHARED, 7, 1], |_, _, _| panic!()),
            EINVAL
        );
        assert_eq!(
            vm.mmap(
                [0, PAGE, 1, MAP_SHARED, 7, usize::MAX & !(PAGE - 1)],
                |_, _, _| panic!()
            ),
            EOVERFLOW
        );
    }

    #[test]
    fn shared_validate_keeps_shared_rights_and_rejects_unknown_flags() {
        let mut vm = VmLayout::new(BASE);
        let mut req = [0, PAGE, 3, MAP_SHARED_VALIDATE, 7, 0];
        let addr = vm.mmap(req, |_, _, file| {
            assert!(file.unwrap().shared);
            Ok(())
        }) as usize;
        assert!(vm.page_shared(addr));
        req[3] |= 1 << 10;
        assert_eq!(vm.mmap(req, |_, _, _| panic!()), EOPNOTSUPP);
        req[3] = MAP_SHARED_VALIDATE | MAP_ANONYMOUS;
        assert_eq!(vm.mmap(req, |_, _, _| panic!()), EINVAL);
    }

    #[test]
    fn first_fit_reuses_the_earliest_hole_after_hinted_and_fixed_mappings() {
        let mut vm = VmLayout::new(BASE);
        let first = BASE + HEAP_PAGES * PAGE;
        let private = MAP_PRIVATE;
        let fixed = MAP_PRIVATE | MAP_FIXED;
        let map = |vm: &mut VmLayout, addr, pages, flags| {
            vm.mmap(args(addr, pages * PAGE, flags), |_, _, _| Ok(()))
        };
        assert_eq!(
            map(&mut vm, first + 2 * PAGE, 2, private),
            (first + 2 * PAGE) as isize
        );
        assert_eq!(map(&mut vm, 0, 1, private), first as isize);
        // Replacing a live page above the hole must not move the free cursor.
        assert_eq!(
            map(&mut vm, first + 2 * PAGE, 1, fixed),
            (first + 2 * PAGE) as isize
        );
        assert_eq!(
            vm.mmap(args(0, PAGE, private), |_, _, _| Err(ENOMEM)),
            ENOMEM
        );
        assert_eq!(map(&mut vm, 0, 2, private), (first + 4 * PAGE) as isize);
        assert_eq!(map(&mut vm, 0, 1, private), (first + PAGE) as isize);
        assert_eq!(map(&mut vm, 0, 1, private), (first + 6 * PAGE) as isize);
        // An unmap can straddle the end of brk and the start of mmap.
        assert_eq!(vm.munmap(first - PAGE, 2 * PAGE, |_| {}), 0);
        assert_eq!(map(&mut vm, 0, 1, private), first as isize);
    }

    #[test]
    fn stack_hint_preserves_guard_and_private_pages() {
        let mut vm = VmLayout::new(BASE);
        let flags = MAP_PRIVATE | MAP_ANONYMOUS | MAP_STACK;
        let addr = vm.mmap(
            [0, 3 * PAGE, 0, flags, usize::MAX, 0],
            |range, prot, file| {
                assert_eq!(range.len(), 3 * PAGE);
                assert_eq!((prot, file), (0, None));
                Ok(())
            },
        );
        assert!(addr > 0);
        let addr = addr as usize;
        assert_eq!(vm.mprotect(addr + PAGE, 2 * PAGE, 3, |_, _| Ok(())), 0);
        assert_eq!(vm.page_prot(addr), Some(0));
        assert_eq!(vm.page_prot(addr + PAGE), Some(3));
        assert!(!vm.page_shared(addr + PAGE));
        assert_eq!(vm.munmap(addr, 3 * PAGE, |_| {}), 0);
        assert_eq!(vm.page_prot(addr), None);
    }

    #[test]
    fn mprotect_retains_guard_reservations_and_neighboring_permissions() {
        let mut vm = VmLayout::new(BASE);
        let addr = vm.mmap(args(0, 4 * PAGE, MAP_SHARED), |_, _, _| Ok(())) as usize;
        let guard = addr + PAGE;
        assert_eq!(
            vm.mprotect(guard, PAGE + 1, 0, |range, prot| {
                assert_eq!(range, guard..guard + 2 * PAGE);
                assert_eq!(prot, 0);
                Ok(())
            }),
            0
        );
        assert_eq!(vm.page_prot(addr), Some(3));
        assert_eq!(vm.page_prot(guard), Some(0));
        assert_eq!(vm.page_prot(guard + PAGE), Some(0));
        assert_eq!(vm.page_prot(guard + 2 * PAGE), Some(3));
        assert!(vm.page_shared(guard));
        assert_eq!(
            vm.mmap(
                args(guard, PAGE, MAP_PRIVATE | MAP_FIXED_NOREPLACE),
                |_, _, _| panic!()
            ),
            EEXIST
        );
        assert_eq!(vm.mprotect(guard + PAGE, PAGE, 3, |_, _| Ok(())), 0);
        assert_eq!(vm.page_prot(guard), Some(0));
        assert_eq!(vm.page_prot(guard + PAGE), Some(3));
    }

    #[test]
    fn mprotect_rejects_unmapped_ranges_and_preserves_access_on_backend_error() {
        let mut vm = VmLayout::new(BASE);
        let addr = vm.mmap([0, PAGE, 1, MAP_SHARED, 3, 0], |_, _, _| Ok(())) as usize;
        assert_eq!(vm.mprotect(addr, 0, 0, |_, _| panic!()), 0);
        assert_eq!(protect_range(0, usize::MAX, 1), Err(ENOMEM));
        assert_eq!(protect_range(addr, PAGE + 1, 3), Ok(addr..addr + 2 * PAGE));
        assert_eq!(vm.mprotect(addr + 1, PAGE, 1, |_, _| panic!()), EINVAL);
        assert_eq!(vm.mprotect(addr, PAGE, 8, |_, _| panic!()), EINVAL);
        assert_eq!(vm.mprotect(BASE - PAGE, PAGE, 1, |_, _| panic!()), ENOMEM);
        assert_eq!(vm.mprotect(addr, usize::MAX, 0, |_, _| panic!()), ENOMEM);
        assert_eq!(vm.mprotect(addr, PAGE + 1, 0, |_, _| panic!()), ENOMEM);
        assert_eq!(vm.mprotect(addr, PAGE, 3, |_, _| Err(-13)), -13);
        assert_eq!(vm.page_prot(addr), Some(1));
        assert!(vm.page_shared(addr));
        assert_eq!(vm.page_prot(addr + PAGE), None);
    }

    #[test]
    fn split_replace_and_share_preserve_unaffected_pages_and_errors() {
        let mut vm = VmLayout::new(BASE);
        let addr = vm.mmap(args(0, 3 * PAGE, MAP_SHARED), |_, _, _| Ok(())) as usize;
        assert!(vm.page_shared(addr + PAGE));
        assert_eq!(
            vm.munmap(addr + PAGE, 1, |r| assert_eq!(
                r,
                addr + PAGE..addr + 2 * PAGE
            )),
            0
        );
        assert_eq!(vm.page_prot(addr + PAGE), None);
        assert!(vm.page_shared(addr + 2 * PAGE));
        assert_eq!(
            vm.mmap(
                args(addr, PAGE, MAP_PRIVATE | MAP_FIXED_NOREPLACE),
                |_, _, _| panic!()
            ),
            EEXIST
        );
        assert_eq!(
            vm.mmap(args(addr, PAGE, MAP_PRIVATE | MAP_FIXED), |_, _, _| Err(
                ENOMEM
            )),
            ENOMEM
        );
        assert!(vm.page_shared(addr));
        assert_eq!(
            vm.mmap(args(addr, PAGE, MAP_PRIVATE | MAP_FIXED), |_, _, _| Ok(())),
            addr as isize
        );
        assert!(!vm.page_shared(addr));
        assert_eq!(
            vm.mmap(args(0, PAGE, MAP_PRIVATE), |_, _, _| Ok(())),
            (addr + PAGE) as isize
        );
        assert_eq!(vm.munmap(addr, usize::MAX, |_| panic!()), EINVAL);
    }
}

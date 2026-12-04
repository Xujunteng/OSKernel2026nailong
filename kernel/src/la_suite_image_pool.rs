// SPDX-License-Identifier: GPL-3.0-only
//! Back resident process images with the QEMU virt high RAM bank when present.
use super::{
    IMAGE_BYTES, PAGE_SIZE, PRIVATE_PAGES, PrivateBacking, ROOT_BACKING, USER_REGION_BYTES,
};
use core::ptr::{addr_of_mut, null_mut};

pub(crate) const PROCESSES: usize = 416;
const LOW_PROCESSES: usize = 8;
const START: usize = 0x8000_0000;
const MAX_PAGES: usize = (704 << 20) / PAGE_SIZE;
const MIN_POOL_BYTES: usize = (LOW_PROCESSES - 1) * IMAGE_BYTES;

#[derive(Clone, Copy)]
struct Extent {
    first: usize,
    pages: usize,
}

impl Extent {
    const EMPTY: Self = Self { first: 0, pages: 0 };

    fn range(self) -> core::ops::Range<usize> {
        self.first..self.first + self.pages
    }
}

struct Pool {
    pages: usize,
    used: [u64; MAX_PAGES.div_ceil(64)],
    extents: [Extent; PROCESSES],
}

impl Pool {
    const EMPTY: Self = Self {
        pages: 0,
        used: [0; MAX_PAGES.div_ceil(64)],
        extents: [Extent::EMPTY; PROCESSES],
    };

    fn mark(&mut self, run: Extent, used: bool) {
        for index in run.range() {
            let bit = 1 << (index % 64);
            let word = &mut self.used[index / 64];
            if used {
                *word |= bit;
            } else {
                *word &= !bit;
            }
        }
    }

    fn reserve(&mut self, group: usize, bytes: usize) -> Result<(), isize> {
        assert!((1..=IMAGE_BYTES).contains(&bytes));
        let needed = bytes.div_ceil(PAGE_SIZE);
        let old = self.extents[group];
        if old.pages >= needed {
            self.mark(
                Extent {
                    first: old.first + needed,
                    pages: old.pages - needed,
                },
                false,
            );
            self.extents[group].pages = needed;
            return Ok(());
        }
        // exec has already prepared all bytes in scratch. The old extent can
        // help fit the new image, but it stays reserved until a full run fits.
        let mut count = 0;
        for index in 0..self.pages {
            if old.range().contains(&index) || self.used[index / 64] & (1 << (index % 64)) == 0 {
                count += 1;
                if count == needed {
                    let new = Extent {
                        first: index + 1 - count,
                        pages: count,
                    };
                    self.mark(old, false);
                    self.mark(new, true);
                    self.extents[group] = new;
                    return Ok(());
                }
            } else {
                count = 0;
            }
        }
        Err(-12) // ENOMEM
    }
}

static mut POOL: Pool = Pool::EMPTY;
static mut LOW_IMAGES: [PrivateBacking; LOW_PROCESSES - 1] =
    [const { PrivateBacking::EMPTY }; LOW_PROCESSES - 1];

pub(super) fn process_limit() -> usize {
    // SAFETY: only the boot hart owns the pool.
    if unsafe { (*addr_of_mut!(POOL)).pages == 0 } {
        LOW_PROCESSES
    } else {
        PROCESSES
    }
}

#[repr(C, align(4096))]
struct Tail {
    stack: [u8; USER_REGION_BYTES],
    flags: [u8; PRIVATE_PAGES],
}
static mut TAILS: [Tail; PROCESSES - 1] = [const {
    Tail {
        stack: [0; USER_REGION_BYTES],
        flags: [0; PRIVATE_PAGES],
    }
}; PROCESSES - 1];

#[derive(Clone, Copy)]
pub(super) struct View {
    pub image: *mut u8,
    pub stack: *mut [u8; USER_REGION_BYTES],
    pub flags: *mut [u8; PRIVATE_PAGES],
}

pub(super) fn view(group: usize) -> View {
    if group == 0 || process_limit() == LOW_PROCESSES {
        let base = if group == 0 {
            addr_of_mut!(ROOT_BACKING)
        } else {
            assert!(group < LOW_PROCESSES);
            // SAFETY: the group identifies a statically reserved low RAM slot.
            unsafe {
                addr_of_mut!(LOW_IMAGES)
                    .cast::<PrivateBacking>()
                    .add(group - 1)
            }
        };
        // SAFETY: use raw component pointers while PLV3 is stopped.
        return unsafe {
            View {
                image: addr_of_mut!((*base).image).cast(),
                stack: addr_of_mut!((*base).stack),
                flags: addr_of_mut!((*base).flags),
            }
        };
    }
    assert!(group < PROCESSES);
    // SAFETY: use raw component pointers while PLV3 is stopped.
    unsafe {
        let extent = (*addr_of_mut!(POOL)).extents[group];
        let tail = addr_of_mut!(TAILS).cast::<Tail>().add(group - 1);
        View {
            image: if extent.pages == 0 {
                null_mut()
            } else {
                (START + extent.first * PAGE_SIZE) as *mut u8
            },
            stack: addr_of_mut!((*tail).stack),
            flags: addr_of_mut!((*tail).flags),
        }
    }
}

fn ensure_image(group: usize, bytes: usize) -> Result<View, isize> {
    if group != 0 && process_limit() == PROCESSES {
        // SAFETY: only the stopped suite touches the extents and bitmap.
        unsafe { (&mut *addr_of_mut!(POOL)).reserve(group, bytes)? };
    }
    Ok(view(group))
}

pub(super) fn release(group: usize) {
    // SAFETY: the departing address space can no longer enter PLV3.
    let pool = unsafe { &mut *addr_of_mut!(POOL) };
    let old = core::mem::replace(&mut pool.extents[group], Extent::EMPTY);
    pool.mark(old, false);
}

pub(super) fn reset() {
    // SAFETY: no task from a preceding case survives the runner.
    let pool = unsafe { &mut *addr_of_mut!(POOL) };
    pool.used.fill(0);
    pool.extents.fill(Extent::EMPTY);
}

pub(super) fn fork(owner: usize, group: usize, bytes: usize) -> Result<(), isize> {
    let src = view(owner);
    let dst = ensure_image(group, bytes)?;
    // SAFETY: groups own disjoint extents. PLV3 remains stopped.
    unsafe {
        src.image.copy_to_nonoverlapping(dst.image, bytes);
        src.stack.copy_to_nonoverlapping(dst.stack, 1);
        src.flags.copy_to_nonoverlapping(dst.flags, 1);
    }
    Ok(())
}

static mut EXEC_IMAGE: [u8; IMAGE_BYTES] = [0; IMAGE_BYTES];
static mut EXEC_STACK: [u8; USER_REGION_BYTES] = [0; USER_REGION_BYTES];

pub(super) fn exec(
    group: usize,
    path: &str,
    argv: &[&[u8]],
    envp: &[&[u8]],
    stack_limit: usize,
    program: super::la_user_elf::Program<'_>,
) -> Result<super::la_user_elf::UserStart, isize> {
    // SAFETY: this synchronous exec exclusively owns the scratch buffers.
    unsafe {
        let image = &mut *addr_of_mut!(EXEC_IMAGE);
        let stack = &mut *addr_of_mut!(EXEC_STACK);
        let start = program.exec(path, argv, envp, stack_limit, image, stack)?;
        let len = start.mapping.used_bytes();
        let dst = ensure_image(group, len)?;
        image.as_ptr().copy_to_nonoverlapping(dst.image, len);
        core::ptr::copy_nonoverlapping(stack, dst.stack, 1);
        Ok(start)
    }
}

pub(super) unsafe fn init(dtb: usize) {
    const SLOT: usize = 1024 * 1024;
    if dtb != 0x100000 {
        return;
    }
    // SAFETY: QEMU virt reserves this low-memory FDT slot before kernel entry.
    let data = unsafe { core::slice::from_raw_parts(dtb as *const u8, SLOT) };
    let field = |n| u32::from_be_bytes(data[n..n + 4].try_into().unwrap()) as usize;
    let len = field(4);
    if !(40..=SLOT).contains(&len) || field(8) + field(36) > len || field(12) + field(32) > len {
        return;
    }
    let Ok(tree) = fdt::Fdt::new_unaligned_fallible(&data[..len]) else {
        return;
    };
    // Use the low slots for FDTs with named firmware reservations.
    if !matches!(tree.find_node("/reserved-memory"), Ok(None)) {
        return;
    }
    let Ok(Some(high)) = tree.find_node("/memory@80000000") else {
        return;
    };
    let Ok(Some(reg)) = high.reg() else { return };
    let Some(ent) = reg.iter_raw().next() else {
        return;
    };
    let (Ok(addr), Ok(bytes)) = (
        <[u8; 8]>::try_from(ent.address),
        <[u8; 8]>::try_from(ent.len),
    ) else {
        return;
    };
    if u64::from_be_bytes(addr) as usize != START {
        return;
    }
    let bytes = (u64::from_be_bytes(bytes) as usize).min(MAX_PAGES * PAGE_SIZE);
    let Some(bytes) = usable_high_ram(&data[..len], bytes) else {
        return;
    };
    // Retain the existing seven maximum-size child images on small guests.
    if bytes < MIN_POOL_BYTES {
        return;
    }
    let pages = bytes / PAGE_SIZE;
    // SAFETY: init runs once on the boot hart before any user process.
    unsafe { (*addr_of_mut!(POOL)).pages = pages };
    crate::la::mm::set_user_high_ram(START, START + pages * PAGE_SIZE);
    crate::println!("[la-image-pool] pages={}", pages);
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

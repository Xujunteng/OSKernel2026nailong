// SPDX-License-Identifier: GPL-3.0-only
//! Anonymous and file-backed pages for the single-hart LoongArch disk suite.
//! Only the selected process has hardware leaves. All processes retain their
//! own page lists while stopped. Shared mappings retain reference-counted
//! frames at fork; private ones receive distinct physical pages.
use super::SuiteFiles;
use super::suite_process::LIMIT;
use crate::la::mm::{AddressSpace, PAGE_SIZE};
use crate::la_user_elf::{VM_BASE as BASE, VM_BYTES};
use crate::linux_vm::{ARENA_PAGES, FileMapping, MAP_SHARED, PAGE, VmLayout};
use crate::vfs::{FilePage, FileState};
use core::ops::Range;
use core::ptr::{NonNull, addr_of_mut};

const FRAMES: usize = ARENA_PAGES;
const ENOMEM: isize = -12;
const _: () = assert!(PAGE == PAGE_SIZE && FRAMES < u16::MAX as usize && LIMIT < u8::MAX as usize);
// The ELF validator reserves this entire interval for brk and mmap.
const _: () = assert!(BASE.is_multiple_of(2 << 20) && ARENA_PAGES * PAGE == VM_BYTES);

#[repr(C, align(4096))]
struct Page([u8; PAGE]);
static mut DATA: [Page; FRAMES] = [const { Page([0; PAGE]) }; FRAMES];

#[derive(Clone, Copy)]
enum Backing {
    Empty,
    // Nonzero frame ID in the private arena.
    Anon(u16),
    // One pin per mapping, independent of any descriptor's lifetime.
    File(FilePage),
}

impl Backing {
    fn address(self) -> Option<NonNull<u8>> {
        match self {
            Self::Empty => None,
            Self::Anon(id) => NonNull::new(data(id)),
            Self::File(file) => NonNull::new(file.address() as *mut u8),
        }
    }

    fn release(&mut self, refs: &mut [u8; FRAMES], files: &mut FileState) {
        match core::mem::replace(self, Self::Empty) {
            Self::Empty => {}
            Self::Anon(id) => refs[usize::from(id) - 1] -= 1,
            Self::File(file) => files.release_file_page(file),
        }
    }
}

#[derive(Clone, Copy)]
struct Pages([Backing; ARENA_PAGES]);

struct Manager {
    active: usize,
    layouts: [VmLayout; LIMIT],
    pages: [Pages; LIMIT],
    refs: [u8; FRAMES],
    // Preflight pins without changing existing mappings or using trap stack.
    pending: [Option<FilePage>; ARENA_PAGES],
}

static mut VM: Manager = Manager {
    active: 0,
    layouts: [VmLayout::new(BASE); LIMIT],
    pages: [Pages([Backing::Empty; ARENA_PAGES]); LIMIT],
    refs: [0; FRAMES],
    pending: [None; ARENA_PAGES],
};

fn with_vm<R>(f: impl FnOnce(&mut Manager) -> R) -> R {
    // SAFETY: all callers run on the only hart with PLV3 stopped. No closure
    // calls another VM entry point or retains a reference into the manager.
    unsafe { f(&mut *addr_of_mut!(VM)) }
}

fn data(id: u16) -> *mut u8 {
    debug_assert!((1..=FRAMES).contains(&usize::from(id)));
    // SAFETY: each nonzero frame ID comes from allocate and remains reserved
    // until the last reference is dropped. Raw pointers never cross a user run.
    unsafe { addr_of_mut!(DATA[usize::from(id) - 1].0).cast() }
}

fn allocate(refs: &mut [u8; FRAMES]) -> u16 {
    let index = refs
        .iter()
        .position(|&n| n == 0)
        .expect("VM capacity preflight");
    refs[index] = 1;
    (index + 1) as u16
}

fn free_count(refs: &[u8; FRAMES]) -> usize {
    refs.iter().filter(|&&n| n == 0).count()
}

/// Count physical frames in the anonymous allocator. File-backed mappings
/// use the VFS pool, and the preallocated image and stack slots lie outside
/// both allocators. A fork can give several tasks the same shared frame.
pub(crate) fn memory() -> crate::vfs::memory::MemoryPages {
    with_vm(|vm| {
        let mut shared_frames = [false; FRAMES];
        for (layout, pages) in vm.layouts.iter().zip(&vm.pages) {
            for (index, &backing) in pages.0.iter().enumerate() {
                if let Backing::Anon(id) = backing
                    && layout.page_shared(BASE + index * PAGE)
                {
                    shared_frames[usize::from(id) - 1] = true;
                }
            }
        }
        let shared = shared_frames.iter().filter(|&&used| used).count();
        crate::vfs::memory::MemoryPages {
            total: FRAMES,
            free: free_count(&vm.refs),
            shared,
            cached: shared, // Linux includes resident shmem pages in Cached.
        }
    })
}

fn install(space: &mut AddressSpace<'_>, va: usize, backing: Backing, prot: u8) {
    if prot != 0 {
        // SAFETY: both pools only hand out aligned, reserved low RAM pages.
        // PLV3 is stopped, and TLB entries are invalidated before resuming it.
        unsafe {
            space.map_user_access(
                va,
                backing.address().expect("accessible page has backing"),
                prot & 1 != 0,
                prot & 2 != 0,
                prot & 4 != 0,
            )
        }
        .expect("bounded LA suite page tables");
    }
}

impl Pages {
    fn reset_range(
        &mut self,
        range: Range<usize>,
        refs: &mut [u8; FRAMES],
        space: &mut AddressSpace<'_>,
        files: &mut FileState,
    ) {
        for va in range.step_by(PAGE) {
            let slot = &mut self.0[(va - BASE) / PAGE];
            if !matches!(slot, Backing::Empty) {
                let _ = space.unmap_user(va);
                slot.release(refs, files);
            }
        }
    }

    fn replace(
        &mut self,
        range: Range<usize>,
        prot: Option<u8>,
        shared: bool,
        refs: &mut [u8; FRAMES],
        space: &mut AddressSpace<'_>,
        files: &mut FileState,
    ) -> Result<(), isize> {
        let first = (range.start - BASE) / PAGE;
        let last = (range.end - BASE) / PAGE;
        // Keep a shared anonymous frame across fork even if both processes
        // initially have PROT_NONE. Private inaccessible pages can be lazy.
        let backed = prot.filter(|&access| shared || access != 0);
        // MAP_FIXED may reclaim private pages from the replaced interval.
        // Preflight before touching either backing or PTEs preserves the
        // former mapping on ENOMEM, including shared frames held by children.
        if backed.is_some() {
            let reclaimed = self.0[first..last]
                .iter()
                .filter(|slot| matches!(slot, Backing::Anon(id) if refs[usize::from(*id) - 1] == 1))
                .count();
            if free_count(refs) + reclaimed < last - first {
                return Err(ENOMEM);
            }
        }
        self.reset_range(range.clone(), refs, space, files);
        if let Some(prot) = backed {
            for (offset, slot) in self.0[first..last].iter_mut().enumerate() {
                let id = allocate(refs);
                // SAFETY: this freshly allocated page is exclusive and not yet mapped.
                unsafe { data(id).write_bytes(0, PAGE) };
                *slot = Backing::Anon(id);
                install(space, range.start + offset * PAGE, *slot, prot);
            }
        }
        Ok(())
    }

    fn protect(
        &mut self,
        range: Range<usize>,
        prot: u8,
        refs: &mut [u8; FRAMES],
        space: &mut AddressSpace<'_>,
    ) -> Result<(), isize> {
        let slots = &mut self.0[(range.start - BASE) / PAGE..(range.end - BASE) / PAGE];
        if prot & 2 != 0
            && slots
                .iter()
                .any(|s| matches!(s, Backing::File(f) if !f.may_write))
        {
            return Err(-13); // EACCES, including when the original fd has been closed.
        }
        let missing = slots.iter().filter(|s| matches!(s, Backing::Empty)).count();
        if prot != 0 && free_count(refs) < missing {
            return Err(ENOMEM);
        }
        for (va, slot) in range.step_by(PAGE).zip(slots) {
            if prot != 0 && matches!(slot, Backing::Empty) {
                let id = allocate(refs);
                // SAFETY: a newly reserved anonymous frame has no live aliases.
                unsafe { data(id).write_bytes(0, PAGE) };
                *slot = Backing::Anon(id);
            }
            let _ = space.unmap_user(va);
            install(space, va, *slot, prot);
        }
        Ok(())
    }

    fn detach(&self, space: &mut AddressSpace<'_>) {
        for (index, page) in self.0.iter().enumerate() {
            if !matches!(page, Backing::Empty) {
                let _ = space.unmap_user(BASE + index * PAGE);
            }
        }
    }
}

impl Manager {
    fn discard(&mut self, task: usize, files: &mut FileState) {
        for slot in &mut self.pages[task].0 {
            slot.release(&mut self.refs, files);
        }
        self.layouts[task] = VmLayout::new(BASE);
    }
}

pub(super) fn finish(space: &mut AddressSpace<'_>, files: &mut FileState) {
    with_vm(|vm| {
        // Drop every pin before the runner resets this case's VFS workspace.
        vm.pages[vm.active].detach(space);
        for task in 0..LIMIT {
            vm.discard(task, files);
        }
        vm.active = 0;
    });
}

fn pin_file_pages(
    files: &mut SuiteFiles<'_, '_>,
    file: FileMapping,
    writable: bool,
    pending: &mut [Option<FilePage>],
) -> Result<(), isize> {
    for index in 0..pending.len() {
        // VmLayout has checked alignment and overflow for the full interval.
        let offset = file.offset + index * PAGE;
        match files
            .descriptors
            .map_file_page(files.disk, file.fd, offset, writable)
        {
            Ok(page) => pending[index] = Some(page),
            Err(error) => {
                for pin in &mut pending[..index] {
                    files.descriptors.release_file_page(pin.take().unwrap());
                }
                return Err(error);
            }
        }
    }
    Ok(())
}

pub(super) fn syscall(
    id: usize,
    args: [usize; 6],
    space: &mut AddressSpace<'_>,
    files: &mut SuiteFiles<'_, '_>,
) -> isize {
    if id == 226
        && let Some(result) = super::mprotect_image(args[0], args[1], args[2], space)
    {
        return result;
    }
    with_vm(|vm| {
        let task = vm.active;
        let pages = &mut vm.pages[task];
        let layout = &mut vm.layouts[task];
        let refs = &mut vm.refs;
        match id {
            214 => layout.brk(args[0], |r, p| {
                pages.replace(r, p, false, refs, space, files.descriptors)
            }) as isize,
            215 => layout.munmap(args[0], args[1], |r| {
                pages.reset_range(r, refs, space, files.descriptors)
            }),
            222 => layout.mmap(args, |r, prot, file| {
                let Some(file) = file else {
                    return pages.replace(
                        r,
                        Some(prot),
                        args[3] & 3 == MAP_SHARED,
                        refs,
                        space,
                        files.descriptors,
                    );
                };
                if args[3] & 3 != MAP_SHARED {
                    return Err(-95); // EOPNOTSUPP: LA only has shared file pages.
                }
                // Pin the entire new interval before replacing anything. A
                // MAP_FIXED request can retain the same file page it removes.
                let pending = &mut vm.pending[..r.len() / PAGE];
                pin_file_pages(files, file, prot & 2 != 0, pending)?;
                pages.reset_range(r.clone(), refs, space, files.descriptors);
                for (va, pin) in r.step_by(PAGE).zip(pending) {
                    let backing = Backing::File(pin.take().unwrap());
                    pages.0[(va - BASE) / PAGE] = backing;
                    install(space, va, backing, prot);
                }
                Ok(())
            }),
            226 => layout.mprotect(args[0], args[1], args[2], |range, prot| {
                pages.protect(range, prot, refs, space)
            }),
            _ => unreachable!(),
        }
    })
}

pub(super) fn fork(child: usize, files: &mut FileState) -> Result<(), isize> {
    with_vm(|vm| {
        let parent = vm.active;
        let layout = &vm.layouts[parent];
        let needed = vm.pages[parent]
            .0
            .iter()
            .enumerate()
            .filter(|&(i, slot)| {
                matches!(slot, Backing::Anon(_)) && !layout.page_shared(BASE + i * PAGE)
            })
            .count();
        if free_count(&vm.refs) < needed {
            return Err(ENOMEM);
        }
        vm.layouts[child] = vm.layouts[parent];
        for i in 0..ARENA_PAGES {
            vm.pages[child].0[i] = match vm.pages[parent].0[i] {
                Backing::Empty => Backing::Empty,
                Backing::File(page) => {
                    files.retain_file_page(page);
                    Backing::File(page)
                }
                Backing::Anon(source) if vm.layouts[parent].page_shared(BASE + i * PAGE) => {
                    vm.refs[usize::from(source) - 1] += 1;
                    Backing::Anon(source)
                }
                Backing::Anon(source) => {
                    let target = allocate(&mut vm.refs);
                    // SAFETY: PLV3 is stopped. A new frame cannot alias a live source.
                    unsafe { data(source).copy_to_nonoverlapping(data(target), PAGE) };
                    Backing::Anon(target)
                }
            };
        }
        Ok(())
    })
}

pub(super) fn select(task: usize, space: &mut AddressSpace<'_>) {
    with_vm(|vm| {
        vm.pages[vm.active].detach(space);
        vm.active = task;
        for (i, &backing) in vm.pages[task].0.iter().enumerate() {
            if !matches!(backing, Backing::Empty) {
                let va = BASE + i * PAGE;
                install(space, va, backing, vm.layouts[task].page_prot(va).unwrap());
            }
        }
    });
}

pub(super) fn exit(space: &mut AddressSpace<'_>, files: &mut FileState) {
    with_vm(|vm| {
        vm.pages[vm.active].detach(space);
        vm.discard(vm.active, files);
    });
}

pub(super) fn discard(task: usize, files: &mut FileState) {
    with_vm(|vm| {
        debug_assert_ne!(task, vm.active);
        vm.discard(task, files);
    });
}

/// Translate the current process's user pointer for a synchronous kernel copy.
/// Adjacent VAs may refer to noncontiguous frames after fork or partial unmap.
pub(super) fn chunk(va: usize, write: bool) -> Option<(*mut u8, usize)> {
    with_vm(|vm| {
        let task = vm.active;
        let prot = vm.layouts[task].page_prot(va)?;
        let required = if write { 2 } else { 1 };
        if prot & required == 0 {
            return None;
        }
        let offset = va % PAGE;
        let backing = vm.pages[task].0[(va - BASE) / PAGE].address()?;
        // SAFETY: page_prot succeeded and the offset is strictly within this page.
        Some((unsafe { backing.as_ptr().add(offset) }, PAGE - offset))
    })
}

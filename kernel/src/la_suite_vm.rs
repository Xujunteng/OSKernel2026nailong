// SPDX-License-Identifier: GPL-3.0-only
//! Anonymous backing for the single-hart LoongArch disk-suite address spaces.
//! Only the selected process has hardware leaves. All processes retain their
//! own page lists while stopped. Shared mappings retain reference-counted
//! frames at fork; private ones receive distinct physical pages.
use super::suite_process::LIMIT;
use crate::la::mm::{AddressSpace, PAGE_SIZE};
use crate::linux_vm::{ARENA_PAGES, PAGE, VmLayout};
use core::ops::Range;
use core::ptr::{NonNull, addr_of_mut};

const BASE: usize = 0x0040_0000;
const FRAMES: usize = ARENA_PAGES;
const ENOMEM: isize = -12;
const _: () = assert!(PAGE == PAGE_SIZE && FRAMES < u16::MAX as usize && LIMIT < u8::MAX as usize);
// IMAGE and STACK share the low 2 MiB leaf directory. This arena needs just
// one additional leaf directory under the same middle directory.
const _: () = assert!(BASE.is_multiple_of(2 << 20) && ARENA_PAGES * PAGE <= 2 << 20);

#[repr(C, align(4096))]
struct Page([u8; PAGE]);
static mut DATA: [Page; FRAMES] = [const { Page([0; PAGE]) }; FRAMES];

/// Nonzero IDs index DATA. Reference counts cover every task slot, including
/// tasks which are stopped while another address space is in the hardware.
#[derive(Clone, Copy)]
struct Pages([u16; ARENA_PAGES]);

struct Manager {
    active: usize,
    layouts: [VmLayout; LIMIT],
    pages: [Pages; LIMIT],
    refs: [u8; FRAMES],
}

static mut VM: Manager = Manager {
    active: 0,
    layouts: [VmLayout::new(BASE); LIMIT],
    pages: [Pages([0; ARENA_PAGES]); LIMIT],
    refs: [0; FRAMES],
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

fn release(slot: &mut u16, refs: &mut [u8; FRAMES]) {
    if *slot != 0 {
        refs[usize::from(*slot) - 1] -= 1;
        *slot = 0;
    }
}

fn install(space: &mut AddressSpace<'_>, va: usize, id: u16, prot: u8) {
    if prot != 0 {
        // SAFETY: the pool only hands out aligned, reserved low RAM pages.
        // PLV3 is stopped, and TLB entries are invalidated before resuming it.
        unsafe {
            space.map_user_access(
                va,
                NonNull::new(data(id)).unwrap(),
                prot & 1 != 0,
                prot & 2 != 0,
                prot & 4 != 0,
            )
        }
        .expect("bounded LA suite page tables");
    }
}

impl Pages {
    fn replace(
        &mut self,
        range: Range<usize>,
        prot: Option<u8>,
        refs: &mut [u8; FRAMES],
        space: &mut AddressSpace<'_>,
    ) -> Result<(), isize> {
        let first = (range.start - BASE) / PAGE;
        let last = (range.end - BASE) / PAGE;
        let slots = &mut self.0[first..last];
        // VmLayout retains a PROT_NONE reservation, including across fork.
        // With no user access it needs neither RAM nor a hardware leaf.
        let backed = prot.filter(|&access| access != 0);
        // MAP_FIXED may reclaim private pages from the replaced interval.
        // Preflight before touching either backing or PTEs preserves the
        // former mapping on ENOMEM, including shared frames held by children.
        if backed.is_some() {
            let reclaimed = slots
                .iter()
                .filter(|&&id| id != 0 && refs[usize::from(id) - 1] == 1)
                .count();
            if free_count(refs) + reclaimed < slots.len() {
                return Err(ENOMEM);
            }
        }
        for (offset, id) in slots.iter_mut().enumerate() {
            if *id != 0 {
                space.unmap_user(range.start + offset * PAGE);
                release(id, refs);
            }
        }
        if let Some(prot) = backed {
            for (offset, id) in slots.iter_mut().enumerate() {
                *id = allocate(refs);
                // SAFETY: this freshly allocated page is exclusive and not yet mapped.
                unsafe { data(*id).write_bytes(0, PAGE) };
                install(space, range.start + offset * PAGE, *id, prot);
            }
        }
        Ok(())
    }

    fn detach(&self, space: &mut AddressSpace<'_>) {
        for (index, &id) in self.0.iter().enumerate() {
            if id != 0 {
                space.unmap_user(BASE + index * PAGE);
            }
        }
    }
}

impl Manager {
    fn discard(&mut self, task: usize) {
        for id in &mut self.pages[task].0 {
            release(id, &mut self.refs);
        }
        self.layouts[task] = VmLayout::new(BASE);
    }
}

pub(super) fn start() {
    with_vm(|vm| {
        // Each suite program starts with fresh hardware tables and no inherited
        // descendants. Also reclaim any slots left by an aborted prior run.
        for task in 0..LIMIT {
            vm.discard(task);
        }
        vm.active = 0;
    });
}

pub(super) fn syscall(id: usize, args: [usize; 6], space: &mut AddressSpace<'_>) -> isize {
    with_vm(|vm| {
        let task = vm.active;
        let pages = &mut vm.pages[task];
        let layout = &mut vm.layouts[task];
        let refs = &mut vm.refs;
        match id {
            214 => layout.brk(args[0], |r, p| pages.replace(r, p, refs, space)) as isize,
            215 => layout.munmap(args[0], args[1], |r| {
                pages
                    .replace(r, None, refs, space)
                    .expect("unmap needs no frames")
            }),
            222 => layout.mmap(args, |r, p, _| pages.replace(r, Some(p), refs, space)),
            _ => unreachable!(),
        }
    })
}

pub(super) fn fork(child: usize) -> Result<(), isize> {
    with_vm(|vm| {
        let parent = vm.active;
        let layout = &vm.layouts[parent];
        let needed = vm.pages[parent]
            .0
            .iter()
            .enumerate()
            .filter(|&(i, &id)| id != 0 && !layout.page_shared(BASE + i * PAGE))
            .count();
        if free_count(&vm.refs) < needed {
            return Err(ENOMEM);
        }
        vm.layouts[child] = vm.layouts[parent];
        for i in 0..ARENA_PAGES {
            let source = vm.pages[parent].0[i];
            if source == 0 {
                continue;
            }
            let id = if vm.layouts[parent].page_shared(BASE + i * PAGE) {
                vm.refs[usize::from(source) - 1] += 1;
                source
            } else {
                let target = allocate(&mut vm.refs);
                // SAFETY: PLV3 is stopped. A new frame cannot alias a live source.
                unsafe { data(source).copy_to_nonoverlapping(data(target), PAGE) };
                target
            };
            vm.pages[child].0[i] = id;
        }
        Ok(())
    })
}

pub(super) fn select(task: usize, space: &mut AddressSpace<'_>) {
    with_vm(|vm| {
        vm.pages[vm.active].detach(space);
        vm.active = task;
        for (i, &id) in vm.pages[task].0.iter().enumerate() {
            if id != 0 {
                let va = BASE + i * PAGE;
                install(space, va, id, vm.layouts[task].page_prot(va).unwrap());
            }
        }
    });
}

pub(super) fn exit(space: &mut AddressSpace<'_>) {
    with_vm(|vm| {
        vm.pages[vm.active].detach(space);
        vm.discard(vm.active);
    });
}

pub(super) fn discard(task: usize) {
    with_vm(|vm| {
        debug_assert_ne!(task, vm.active);
        vm.discard(task);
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
        let id = vm.pages[task].0[(va - BASE) / PAGE];
        // SAFETY: page_prot succeeded and the offset is strictly within this page.
        Some((unsafe { data(id).add(offset) }, PAGE - offset))
    })
}

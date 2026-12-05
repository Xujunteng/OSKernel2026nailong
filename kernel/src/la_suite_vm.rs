// SPDX-License-Identifier: GPL-3.0-only
//! Anonymous and file-backed pages for the single-hart LoongArch disk suite.
//! Only the selected process has hardware leaves. All processes retain their
//! own page lists while stopped. Shared mappings retain reference-counted
//! frames across fork; private frames split on the first write.
use super::SuiteFiles;
use super::suite_process::LIMIT;
use crate::la::mm::{AddressSpace, PAGE_SIZE};
use crate::la_user_elf::{VM_BASE as BASE, VM_BYTES};
use crate::linux_vm::{ARENA_PAGES, FileMapping, MAP_SHARED, PAGE, VmLayout, sync_mapped_range};
use crate::vfs::{FilePage, FileState};
use alloc::vec::Vec;
use core::ops::Range;
use core::ptr::{NonNull, addr_of_mut};

#[path = "la_suite_shm.rs"]
pub(super) mod shm;

// The shared pool can back one complete VM arena. An isolated process may
// populate an admitted private range even when a libc buffer is growing and
// its previous allocation is still live. Untouched pages remain lazy.
const FRAMES: usize = ARENA_PAGES;
const ENOMEM: isize = -12;
const _: () = assert!(PAGE == PAGE_SIZE && FRAMES < u16::MAX as usize && LIMIT < 32768);
// Fixed-address images may shorten this per-process brk/mmap interval.
const _: () = assert!(BASE.is_multiple_of(2 << 20) && ARENA_PAGES * PAGE == VM_BYTES);

#[repr(C, align(4096))]
struct Page([u8; PAGE]);
static ZERO: Page = Page([0; PAGE]);
static mut DATA: [Page; FRAMES] = [const { Page([0; PAGE]) }; FRAMES];

#[derive(Clone, Copy)]
enum Backing {
    Empty,
    // A private anonymous page whose first hardware access was a read.
    Zero,
    PastEof { may_write: bool },
    Shm(u16, u8),
    // Nonzero frame ID in the private arena.
    Anon(u16),
    DeferredPrivateFile(u16),
    PendingExt4(u16),
    Shared(u16),
    // One pin per mapping, independent of any descriptor's lifetime.
    File { slot: u16, flags: u8 },
}

const FILE_MAY_WRITE: u8 = 1;
const FILE_DEFERRED: u8 = 2;
// Keep the per-page representation compact for all 416 process slots.
const _: () = assert!(core::mem::size_of::<Backing>() == 4);

impl Backing {
    fn address(self, refs: &FramePool) -> Option<NonNull<u8>> {
        match self {
            Self::Empty
            | Self::PastEof { .. }
            | Self::DeferredPrivateFile(_)
            | Self::PendingExt4(_) => None,
            Self::File { flags, .. } if flags & FILE_DEFERRED != 0 => None,
            Self::Zero => NonNull::new(ZERO.0.as_ptr().cast_mut()),
            Self::Anon(id) | Self::Shared(id) | Self::Shm(id, _) => NonNull::new(data(id)),
            Self::File { slot, .. } => NonNull::new(refs.file_page(slot).address() as *mut u8),
        }
    }

    fn release(&mut self, refs: &mut FramePool, files: &mut FileState) {
        match core::mem::replace(self, Self::Empty) {
            Self::Empty | Self::Zero | Self::Shm(_, _) | Self::PastEof { .. } => {}
            Self::PendingExt4(slot) => refs.release_ext4(slot),
            Self::Anon(id) | Self::DeferredPrivateFile(id) | Self::Shared(id) => refs.release(id),
            Self::File { slot, .. } => files.release_file_page(refs.file_page(slot)),
        }
    }
}

#[derive(Clone, Copy)]
struct PageBits([u64; ARENA_PAGES.div_ceil(64)]);

impl PageBits {
    const EMPTY: Self = Self([0; ARENA_PAGES.div_ceil(64)]);

    fn indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(word, &bits)| {
            let mut bits = bits;
            core::iter::from_fn(move || {
                if bits == 0 {
                    return None;
                }
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                Some(word * 64 + bit)
            })
        })
    }

    fn insert(&mut self, i: usize) {
        self.0[i / 64] |= 1 << (i % 64);
    }

    fn remove(&mut self, i: usize) {
        self.0[i / 64] &= !(1 << (i % 64));
    }
}

#[derive(Clone, Copy)]
struct Pages([Backing; ARENA_PAGES], PageBits);

struct Frames<'a> {
    task: usize,
    refs: &'a mut FramePool,
    shm: &'a mut shm::Namespace,
}

// VMAs own their frames until unmap: there is no swap. Keep only the locked
// virtual page addresses, since locking one alias must not lock the others.
struct MemoryLocks(Vec<usize>);

impl MemoryLocks {
    const EMPTY: Self = Self(Vec::new());

    fn indices(&self, range: &Range<usize>) -> Range<usize> {
        self.0.partition_point(|&addr| addr < range.start)
            ..self.0.partition_point(|&addr| addr < range.end)
    }

    fn remove(&mut self, range: Range<usize>) {
        let indices = self.indices(&range);
        self.0.drain(indices);
    }
}

struct Manager {
    active: usize,
    shm: shm::Namespace,
    // Kernel copy-out cannot borrow the active AddressSpace. Publish any new
    // or separated frames just before PLV3 resumes, unless switch remaps them.
    refresh: PageBits,
    needs_refresh: bool,
    layouts: [VmLayout; LIMIT],
    pages: [Pages; LIMIT],
    locks: [MemoryLocks; LIMIT],
    refs: FramePool,
    // Stage all file pages before replacing any live mapping.
    pending: [Backing; ARENA_PAGES],
}

static mut VM: Manager = Manager {
    active: 0,
    shm: shm::Namespace::EMPTY,
    refresh: PageBits::EMPTY,
    needs_refresh: false,
    layouts: [VmLayout::new(BASE); LIMIT],
    pages: [Pages([Backing::Empty; ARENA_PAGES], PageBits::EMPTY); LIMIT],
    locks: [const { MemoryLocks::EMPTY }; LIMIT],
    refs: FramePool::EMPTY,
    pending: [Backing::Empty; ARENA_PAGES],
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

// IDs are one-based. Unissued IDs form the initial free range; recycled IDs
// form a singly linked list, so first-write faults never scan occupied frames.
struct FramePool {
    // A live VFS pin prevents reuse of its physical slot. All mappings of the
    // slot share its address, inode and generation. Each owns one VFS reference
    // and keeps its original open-description permissions in Backing::File.
    file_pages: [Option<FilePage>; FilePage::SLOTS],
    pending_ext4: Vec<Option<PendingExt4>>,
    users: [u16; FRAMES],
    recycled: [u16; FRAMES],
    head: u16,
    issued: u16,
    free: usize,
    shared: usize,
}

struct PendingExt4 {
    file: crate::ext4::MappedFile,
    start: usize,
    offset: usize,
    pages: usize,
}

impl FramePool {
    // Only private and MAP_SHARED anonymous frames retain one reference per
    // process (bounded by LIMIT). A SysV segment holds its frames once.
    const SHARED: u16 = 0x8000;
    const EMPTY: Self = Self {
        file_pages: [None; FilePage::SLOTS],
        pending_ext4: Vec::new(),
        users: [0; FRAMES],
        recycled: [0; FRAMES],
        head: 0,
        issued: 0,
        free: FRAMES,
        shared: 0,
    };

    fn reserve_ext4(&mut self, mapping: PendingExt4) -> Result<u16, isize> {
        if let Some(slot) = self
            .pending_ext4
            .iter_mut()
            .position(|entry| entry.is_none())
        {
            self.pending_ext4[slot] = Some(mapping);
            return Ok(slot as u16);
        }
        let slot = u16::try_from(self.pending_ext4.len()).map_err(|_| ENOMEM)?;
        self.pending_ext4.try_reserve(1).map_err(|_| ENOMEM)?;
        self.pending_ext4.push(Some(mapping));
        Ok(slot)
    }

    fn retain_ext4(&mut self, slot: u16) {
        self.pending_ext4[usize::from(slot)]
            .as_mut()
            .expect("live EXT4 mapping")
            .pages += 1;
    }

    fn release_ext4(&mut self, slot: u16) {
        let entry = &mut self.pending_ext4[usize::from(slot)];
        let mapping = entry.as_mut().expect("live EXT4 mapping");
        mapping.pages -= 1;
        if mapping.pages == 0 {
            *entry = None;
        }
    }

    fn file_backing(&mut self, page: FilePage) -> Backing {
        let slot = page.slot();
        self.file_pages[usize::from(slot)] = Some(page);
        Backing::File {
            slot,
            flags: FILE_DEFERRED | if page.may_write { FILE_MAY_WRITE } else { 0 },
        }
    }

    fn file_page(&self, slot: u16) -> FilePage {
        self.file_pages[usize::from(slot)].expect("live file mapping")
    }

    fn allocate(&mut self) -> Option<u16> {
        if self.free == 0 {
            return None;
        }
        let id = if self.head != 0 {
            let id = self.head;
            self.head = self.recycled[usize::from(id) - 1];
            id
        } else {
            self.issued += 1;
            self.issued
        };
        self.free -= 1;
        self.users[usize::from(id) - 1] = 1;
        Some(id)
    }

    fn allocate_shared(&mut self) -> Option<u16> {
        let id = self.allocate()?;
        self.users[usize::from(id) - 1] |= Self::SHARED;
        self.shared += 1;
        Some(id)
    }

    fn users(&self, id: u16) -> u16 {
        self.users[usize::from(id) - 1] & !Self::SHARED
    }

    fn retain(&mut self, id: u16) {
        debug_assert!(self.users(id) > 0 && self.users(id) < LIMIT as u16);
        self.users[usize::from(id) - 1] += 1;
    }

    fn release(&mut self, id: u16) {
        let i = usize::from(id) - 1;
        debug_assert_ne!(self.users(id), 0);
        self.users[i] -= 1;
        if self.users(id) == 0 {
            if self.users[i] & Self::SHARED != 0 {
                self.shared -= 1;
            }
            self.users[i] = 0;
            self.recycled[i] = self.head;
            self.head = id;
            self.free += 1;
        }
    }
}

/// Physical anonymous frames. File cache, ELF images and stacks are separate.
pub(crate) fn memory() -> crate::vfs::memory::MemoryPages {
    with_vm(|vm| crate::vfs::memory::MemoryPages {
        total: FRAMES,
        free: vm.refs.free,
        shared: vm.refs.shared,
        cached: vm.refs.shared,
    })
}

fn install(space: &mut AddressSpace<'_>, va: usize, backing: Backing, prot: u8, refs: &FramePool) {
    let prot = physical_prot(backing, prot, refs);
    if let Some(address) = backing.address(refs).filter(|_| prot != 0) {
        // SAFETY: both pools only hand out aligned, reserved low RAM pages.
        // PLV3 is stopped, and TLB entries are invalidated before resuming it.
        unsafe { space.map_user_access(va, address, prot & 1 != 0, prot & 2 != 0, prot & 4 != 0) }
            .expect("bounded LA suite page tables");
    }
}

impl Pages {
    fn set(&mut self, index: usize, backing: Backing) {
        self.0[index] = backing;
        if matches!(backing, Backing::Empty) {
            self.1.remove(index);
        } else {
            self.1.insert(index);
        }
    }

    fn reset_range(
        &mut self,
        range: Range<usize>,
        frames: &mut Frames<'_>,
        space: &mut AddressSpace<'_>,
        files: &mut FileState,
    ) {
        for va in range.step_by(PAGE) {
            let index = (va - BASE) / PAGE;
            let slot = &mut self.0[index];
            if matches!(slot, Backing::Empty) {
                continue;
            }
            let _ = space.unmap_user(va);
            if let Backing::Shm(_, attach) = *slot {
                frames.shm.unmap_page(frames.task, attach, frames.refs);
            }
            slot.release(frames.refs, files);
            self.1.remove(index);
        }
    }

    fn replace(
        &mut self,
        range: Range<usize>,
        prot: Option<u8>,
        shared: bool,
        frames: &mut Frames<'_>,
        space: &mut AddressSpace<'_>,
        files: &mut FileState,
    ) -> Result<(), isize> {
        // Shared anonymous pages need an identity that survives fork even
        // before access. Empty private pages are implicit in the VM layout.
        let first = (range.start - BASE) / PAGE;
        let last = (range.end - BASE) / PAGE;
        let backed = prot.filter(|_| shared);
        if backed.is_some() {
            let reclaimed = self.0[first..last]
                .iter()
                .filter(|slot| matches!(slot, Backing::Anon(id) | Backing::DeferredPrivateFile(id) | Backing::Shared(id) if frames.refs.users(*id) == 1))
                .count();
            if frames.refs.free + reclaimed < last - first {
                return Err(ENOMEM);
            }
        }
        self.reset_range(range.clone(), frames, space, files);
        if let Some(prot) = backed {
            for (index, va) in (first..last).zip(range.step_by(PAGE)) {
                let id = frames
                    .refs
                    .allocate_shared()
                    .expect("shared range preflight");
                // SAFETY: this freshly allocated page is exclusive and not yet mapped.
                unsafe { data(id).write_bytes(0, PAGE) };
                self.set(index, Backing::Shared(id));
                install(space, va, self.0[index], prot, frames.refs);
            }
        }
        Ok(())
    }

    fn protect(
        &self,
        range: Range<usize>,
        prot: u8,
        frames: &Frames<'_>,
        space: &mut AddressSpace<'_>,
    ) -> Result<(), isize> {
        let slots = &self.0[(range.start - BASE) / PAGE..(range.end - BASE) / PAGE];
        if slots.iter().any(|slot| match slot {
            Backing::File { flags, .. } => prot & 2 != 0 && flags & FILE_MAY_WRITE == 0,
            Backing::PastEof { may_write } => prot & 2 != 0 && !may_write,
            Backing::Shm(_, attach) => !frames.shm.allows(frames.task, *attach, prot),
            _ => false,
        }) {
            return Err(-13); // EACCES, without changing any page.
        }
        for (va, &slot) in range.step_by(PAGE).zip(slots) {
            if !matches!(slot, Backing::Empty) {
                let _ = space.unmap_user(va);
                install(space, va, slot, prot, frames.refs);
            }
        }
        Ok(())
    }

    fn detach(&self, space: &mut AddressSpace<'_>) {
        for index in self.1.indices() {
            let _ = space.unmap_user(BASE + index * PAGE);
        }
    }
}

fn physical_prot(slot: Backing, prot: u8, refs: &FramePool) -> u8 {
    match slot {
        Backing::Zero => prot & !2,
        Backing::Anon(id) if refs.users(id) > 1 => prot & !2,
        _ => prot,
    }
}

impl Manager {
    fn discard(&mut self, task: usize, files: &mut FileState) {
        self.shm.discard(task, &mut self.refs);
        let pages = &mut self.pages[task];
        for i in pages.1.indices() {
            pages.0[i].release(&mut self.refs, files);
        }
        pages.1 = PageBits::EMPTY;
        self.layouts[task] = VmLayout::new(BASE);
        self.locks[task] = MemoryLocks::EMPTY;
    }

    fn lock_memory(
        &mut self,
        space: &mut AddressSpace<'_>,
        address: usize,
        length: usize,
        lock: bool,
    ) -> Result<(), isize> {
        use crate::la::mm::USER_END;

        let start = address & !(PAGE - 1);
        let end = address
            .checked_add(length)
            .and_then(|end| end.checked_next_multiple_of(PAGE))
            .ok_or(-22isize)?;
        if start == end {
            return Ok(());
        }
        if end > USER_END {
            return Err(ENOMEM);
        }
        let range = start..end;
        let task = self.active;
        for va in range.clone().step_by(PAGE) {
            if let Some(prot) = self.layouts[task].page_prot(va) {
                if lock
                    && (prot == 0
                        || matches!(
                            self.pages[task].0[(va - BASE) / PAGE],
                            Backing::PastEof { .. }
                        ))
                {
                    return Err(ENOMEM);
                }
            } else if let Some(access) = super::stack_access(va) {
                if lock && access == 0 {
                    return Err(ENOMEM);
                }
            } else if !space.contains_user_page(va) {
                return Err(ENOMEM);
            }
        }
        let indices = self.locks[task].indices(&range);
        if lock {
            self.locks[task]
                .0
                .try_reserve(range.len() / PAGE - indices.len())
                .map_err(|_| ENOMEM)?;
            for va in range.clone().step_by(PAGE) {
                if let Some(prot) = self.layouts[task].page_prot(va) {
                    let index = (va - BASE) / PAGE;
                    if self.materialize(index, prot & 2 != 0).is_none() {
                        return Err(-11); // The valid range could not be populated.
                    }
                    let _ = space.unmap_user(va);
                    self.install_page(index, space);
                } else {
                    // The image owns stack frames separately from this VM arena.
                    super::install_stack_leaf(va, 7, space);
                }
            }
        }
        let locks = &mut self.locks[task].0;
        locks.drain(indices);
        if lock {
            locks.extend(range.step_by(PAGE));
            locks.sort_unstable();
        }
        Ok(())
    }

    fn mark_refresh(&mut self, index: usize) {
        self.refresh.insert(index);
        self.needs_refresh = true;
    }

    fn install_page(&self, index: usize, space: &mut AddressSpace<'_>) {
        let va = BASE + index * PAGE;
        let slot = self.pages[self.active].0[index];
        if let Some(prot) = self.layouts[self.active].page_prot(va) {
            install(space, va, slot, prot, &self.refs);
        }
    }

    /// Resolve permitted access to an already reserved page. Unwritten
    /// private pages read as zero. Only a writer allocates a private frame.
    fn materialize(&mut self, index: usize, write: bool) -> Option<Backing> {
        let slot = self.pages[self.active].0[index];
        if let Backing::PendingExt4(slot) = slot {
            let frame = self.refs.allocate()?;
            let mapping = self.refs.pending_ext4[usize::from(slot)]
                .as_ref()
                .expect("live EXT4 mapping");
            let offset = mapping.offset + (index - mapping.start) * PAGE;
            // SAFETY: this fresh frame has no PTE or alias until page-in succeeds.
            let dst = unsafe { &mut *data(frame).cast::<[u8; PAGE]>() };
            if crate::la_disk::Disk::read_mapped(&mapping.file, offset as u64, dst).is_err() {
                self.refs.release(frame);
                return None;
            }
            self.refs.release_ext4(slot);
            let backing = Backing::Anon(frame);
            self.pages[self.active].set(index, backing);
            self.mark_refresh(index);
            return Some(backing);
        }
        let (backing, deferred) = match slot {
            Backing::DeferredPrivateFile(id) => (Backing::Anon(id), true),
            Backing::File { slot, flags } if flags & FILE_DEFERRED != 0 => (
                Backing::File {
                    slot,
                    flags: flags & !FILE_DEFERRED,
                },
                true,
            ),
            other => (other, false),
        };
        let source = match backing {
            Backing::Empty if !write => {
                self.pages[self.active].set(index, Backing::Zero);
                return Some(Backing::Zero);
            }
            Backing::Empty | Backing::Zero if write => None,
            Backing::Anon(id) if write && self.refs.users(id) > 1 => Some(id),
            Backing::PastEof { .. } => return None,
            other => {
                if deferred {
                    self.pages[self.active].set(index, other);
                    self.mark_refresh(index);
                }
                return Some(other);
            }
        };
        let id = self.refs.allocate()?;
        // SAFETY: the new frame is exclusive; any source remains pinned by
        // another private mapping for the whole copy.
        unsafe {
            if let Some(source) = source {
                data(source).copy_to_nonoverlapping(data(id), PAGE);
                self.refs.release(source);
            } else {
                data(id).write_bytes(0, PAGE);
            }
        }
        self.pages[self.active].set(index, Backing::Anon(id));
        self.mark_refresh(index);
        Some(Backing::Anon(id))
    }
}

/// Fixed ELF segments above the historical VM window retain their addresses.
pub(super) fn start_image(mapping: &crate::la_user_elf::ImageMapping) {
    let end = mapping
        .segments()
        .iter()
        .map(|s| s.start)
        .filter(|va| (BASE..BASE + VM_BYTES).contains(va))
        .min()
        .unwrap_or(BASE + VM_BYTES);
    with_vm(|vm| vm.layouts[vm.active].set_page_limit((end - BASE) / PAGE));
}

pub(super) fn refresh(space: &mut AddressSpace<'_>) {
    with_vm(|vm| {
        if vm.needs_refresh {
            for i in vm.refresh.indices() {
                let _ = space.unmap_user(BASE + i * PAGE);
                vm.install_page(i, space);
            }
            vm.refresh = PageBits::EMPTY;
            vm.needs_refresh = false;
        }
    });
}

/// Retry a permitted missing-page or write-protection fault. Illegal reads,
/// writes and instruction fetches continue to the existing signal path.
pub(super) fn resolve_fault(address: usize, ecode: usize, space: &mut AddressSpace<'_>) -> bool {
    let access = match ecode {
        1 => 1,
        2 | 4 => 2,
        3 => 4,
        _ => return false,
    };
    with_vm(|vm| {
        let Some(prot) = vm.layouts[vm.active].page_prot(address) else {
            return false;
        };
        if prot & access == 0 {
            return false;
        }
        let i = (address - BASE) / PAGE;
        if vm.materialize(i, access == 2).is_none() {
            return false;
        }
        let _ = space.unmap_user(BASE + i * PAGE);
        vm.install_page(i, space);
        true
    })
}

pub(super) fn finish(space: &mut AddressSpace<'_>, files: &mut FileState) {
    with_vm(|vm| {
        // Drop every pin before the runner resets this case's VFS workspace.
        vm.pages[vm.active].detach(space);
        for task in 0..LIMIT {
            vm.discard(task, files);
        }
        vm.active = 0;
        vm.refresh = PageBits::EMPTY;
        vm.needs_refresh = false;
        vm.shm.finish(&mut vm.refs);
        vm.refs.file_pages.fill(None);
    });
}

fn stage_file_pages(
    files: &mut SuiteFiles<'_, '_>,
    file: FileMapping,
    shared: bool,
    prot: u8,
    start: usize,
    pending: &mut [Backing],
    refs: &mut FramePool,
) -> Result<(), isize> {
    if !shared && let Some(source) = files.descriptors.map_private_ext4(files.disk, file.fd)? {
        let pages = source
            .size()
            .saturating_sub(file.offset as u64)
            .div_ceil(PAGE as u64);
        let count = pages.min(pending.len() as u64) as usize;
        if count != 0 {
            let slot = refs.reserve_ext4(PendingExt4 {
                file: source,
                start,
                offset: file.offset,
                pages: count,
            })?;
            pending[..count].fill(Backing::PendingExt4(slot));
        }
        pending[count..].fill(Backing::PastEof { may_write: true });
        return Ok(());
    }
    let (meta, may_write) =
        files
            .descriptors
            .mapping_metadata(files.disk, file.fd, shared && prot & 2 != 0)?;
    for (index, slot) in pending.iter_mut().enumerate() {
        let offset = file.offset + index * PAGE;
        if offset as u64 >= meta.size {
            *slot = Backing::PastEof {
                may_write: !shared || may_write,
            };
        } else if shared {
            *slot = refs.file_backing(files.descriptors.map_file_page(
                files.disk,
                file.fd,
                offset,
                prot & 2 != 0,
            )?);
        } else {
            let id = refs.allocate().ok_or(ENOMEM)?;
            *slot = Backing::DeferredPrivateFile(id);
            // SAFETY: this reserved frame is unpublished and exclusively owned by pending.
            let dst = unsafe { &mut *data(id).cast::<[u8; PAGE]>() };
            let count = (meta.size - offset as u64).min(PAGE as u64) as usize;
            if files.descriptors.read_node(
                files.disk,
                meta.inode,
                offset as u64,
                &mut dst[..count],
            )? != count
            {
                return Err(-5);
            }
            dst[count..].fill(0);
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
        if matches!(id, 228 | 229) {
            return vm
                .lock_memory(space, args[0], args[1], id == 228)
                .map_or_else(|e| e, |()| 0);
        }
        let task = vm.active;
        let pages = &mut vm.pages[task];
        let layout = &mut vm.layouts[task];
        let locks = &mut vm.locks[task];
        let mut frames = Frames {
            task,
            refs: &mut vm.refs,
            shm: &mut vm.shm,
        };
        match id {
            214 => layout.brk(args[0], |r, p| {
                pages.replace(r.clone(), p, false, &mut frames, space, files.descriptors)?;
                locks.remove(r);
                Ok(())
            }) as isize,
            215 => layout.munmap(args[0], args[1], |r| {
                locks.remove(r.clone());
                pages.reset_range(r, &mut frames, space, files.descriptors);
            }),
            222 => layout.mmap(args, |r, prot, file| {
                let Some(file) = file else {
                    pages.replace(
                        r.clone(),
                        Some(prot),
                        args[3] & 3 == MAP_SHARED,
                        &mut frames,
                        space,
                        files.descriptors,
                    )?;
                    locks.remove(r);
                    return Ok(());
                };
                let pending = &mut vm.pending[..r.len() / PAGE];
                if let Err(err) = stage_file_pages(
                    files,
                    file,
                    args[3] & 3 == MAP_SHARED,
                    prot,
                    (r.start - BASE) / PAGE,
                    pending,
                    frames.refs,
                ) {
                    for page in pending.iter_mut() {
                        page.release(frames.refs, files.descriptors);
                    }
                    return Err(err);
                }
                locks.remove(r.clone());
                pages.reset_range(r.clone(), &mut frames, space, files.descriptors);
                for (va, page) in r.step_by(PAGE).zip(pending) {
                    let backing = core::mem::replace(page, Backing::Empty);
                    pages.set((va - BASE) / PAGE, backing);
                }
                Ok(())
            }),
            227 => sync_mapped_range(
                args,
                |addr| {
                    layout.page_prot(addr).is_some()
                        || super::stack_contains(addr)
                        || space.contains_user_page(addr)
                },
                |range| !locks.indices(&range).is_empty(),
            ),
            226 => layout.mprotect(args[0], args[1], args[2], |range, prot| {
                pages.protect(range, prot, &frames, space)
            }),
            _ => unreachable!(),
        }
    })
}

/// The two optional TID writes can each straddle a page boundary.
pub(super) struct ForkTidPages([usize; 4]);

pub(super) fn fork_tid_pages(
    parent_tid: Option<usize>,
    child_tid: Option<usize>,
) -> Result<ForkTidPages, isize> {
    with_vm(|vm| {
        let mut pages = [ARENA_PAGES; 4];
        let mut count = 0;
        for address in [parent_tid, child_tid].into_iter().flatten() {
            let first = address / PAGE;
            let last = (address + core::mem::size_of::<i32>() - 1) / PAGE;
            for i in (first..=last).filter_map(|p| p.checked_sub(BASE / PAGE)) {
                if matches!(
                    vm.pages[vm.active].0.get(i),
                    Some(Backing::Anon(_) | Backing::DeferredPrivateFile(_))
                ) && !pages[..count].contains(&i)
                {
                    pages[count] = i;
                    count += 1;
                }
            }
        }
        if count > vm.refs.free {
            Err(ENOMEM)
        } else {
            Ok(ForkTidPages(pages))
        }
    })
}

pub(super) fn fork(child: usize, pid: usize, tids: ForkTidPages, files: &mut FileState) {
    with_vm(|vm| {
        let parent = vm.active;
        vm.layouts[child] = vm.layouts[parent];
        let resident = vm.pages[parent].1;
        for index in resident.indices() {
            let slot = vm.pages[parent].0[index];
            match slot {
                Backing::Shared(id) => vm.refs.retain(id),
                Backing::Anon(id) | Backing::DeferredPrivateFile(id) if tids.0.contains(&index) => {
                    // Split both sides before publishing the child. Its first
                    // dispatch can then deliver CHILD_SETTID even if another
                    // process has consumed every remaining frame in the meantime.
                    let frame = vm.refs.allocate().expect("fork TID pages preflight");
                    // SAFETY: the new frame is exclusive and id remains pinned by the parent.
                    unsafe { data(id).copy_to_nonoverlapping(data(frame), PAGE) };
                    vm.pages[child].set(index, Backing::Anon(frame));
                    continue;
                }
                Backing::Anon(id) | Backing::DeferredPrivateFile(id) => {
                    vm.refs.retain(id);
                    if vm.refs.users(id) == 2 {
                        // Revoke the parent's writable leaf before it can run.
                        vm.mark_refresh(index);
                    }
                }
                Backing::File { slot, .. } => files.retain_file_page(vm.refs.file_page(slot)),
                Backing::PendingExt4(slot) => vm.refs.retain_ext4(slot),
                _ => {}
            }
            vm.pages[child].set(index, slot);
        }
        vm.shm.fork(parent, child, pid as u32);
    });
}

pub(super) fn select(task: usize, space: &mut AddressSpace<'_>) {
    // The process switch has just cleared and rebuilt the image page tables.
    with_vm(|vm| {
        vm.active = task;
        vm.refresh = PageBits::EMPTY;
        vm.needs_refresh = false;
        for i in vm.pages[task].1.indices() {
            vm.install_page(i, space);
        }
    });
}

pub(super) fn exit(space: &mut AddressSpace<'_>, files: &mut FileState) {
    with_vm(|vm| {
        vm.pages[vm.active].detach(space);
        vm.discard(vm.active, files);
    });
}

/// An otherwise permitted access to a file page wholly beyond EOF raises SIGBUS.
pub(super) fn past_eof_fault(address: usize, ecode: usize) -> bool {
    let access = match ecode {
        1 => 1, // invalid page on load
        2 => 2, // invalid page on store
        3 => 4, // invalid page on fetch
        _ => return false,
    };
    with_vm(|vm| {
        let task = vm.active;
        vm.layouts[task]
            .page_prot(address)
            .is_some_and(|prot| prot & access != 0)
            && matches!(
                vm.pages[task].0[(address - BASE) / PAGE],
                Backing::PastEof { .. } | Backing::PendingExt4(_)
            )
    })
}

pub(super) fn shared_page(address: usize) -> bool {
    with_vm(|vm| vm.layouts[vm.active].page_shared(address))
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
        let index = (va - BASE) / PAGE;
        // Reading an untouched reservation needs neither a frame nor a leaf.
        let backing = if !write && matches!(vm.pages[task].0[index], Backing::Empty) {
            Backing::Zero
        } else {
            vm.materialize(index, write)?
        }
        .address(&vm.refs)?;
        // SAFETY: page_prot succeeded and the offset is strictly within this page.
        Some((unsafe { backing.as_ptr().add(offset) }, PAGE - offset))
    })
}

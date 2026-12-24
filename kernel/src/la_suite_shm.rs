// SPDX-License-Identifier: GPL-3.0-only
//! System V segments share frames from the LA VM pool. Each attachment is a
//! separate mapping, even when another mapping names the same segment.
use super::super::UserMemory;
use super::*;
use crate::linux_vm::MAP_FIXED_NOREPLACE;
use crate::vfs::User;

const IPC_CREAT: usize = 0o1000;
const IPC_EXCL: usize = 0o2000;
const SHM_DEST: u32 = 0o1000;
const SHM_HUGETLB: usize = 0o4000;
const SHM_RDONLY: usize = 0o10000;
const SHM_RND: usize = 0o20000;
const SHM_REMAP: usize = 0o40000;
const SHM_EXEC: usize = 0o100000;
const EINVAL: isize = -22;
const ENOSPC: isize = -28;
#[path = "../../common/linux_shm.rs"]
mod linux_shm;
use linux_shm::Metadata;
// The disk suite has fixed tables. Backing::Shm carries a per-process u8 slot.
const SEGMENTS: usize = 64;
const ATTACHMENTS: usize = 64;
const MAP_FIXED: usize = 0x10;
const MAP_ANONYMOUS: usize = 0x20;

fn seconds() -> u64 {
    crate::la::rtc::unix_nanoseconds().unwrap_or(0) / 1_000_000_000
}

#[derive(Clone, Copy)]
struct Segment {
    id: i32,
    size: usize,
    head: u16,
    creator: u32,
    meta: Metadata,
}

impl Segment {
    const EMPTY: Self = Self {
        id: -1,
        size: 0,
        head: 0,
        creator: 0,
        meta: Metadata::new(0, 0, (0, 0), 0),
    };
}

#[derive(Clone, Copy)]
struct Attachment {
    addr: usize,
    remaining: usize,
    owner: u32,
    segment: usize,
    writable: bool,
}
impl Attachment {
    const EMPTY: Self = Self {
        addr: 0,
        remaining: 0,
        owner: 0,
        segment: 0,
        writable: false,
    };
}

pub(super) struct Namespace {
    next_id: i32,
    segments: [Segment; SEGMENTS],
    mappings: [[Attachment; ATTACHMENTS]; LIMIT],
    // One link per pool frame. Only live segments reserve and traverse these frames.
    next: [u16; FRAMES],
}

impl Namespace {
    pub(super) fn maps_identity(&self, task: usize, slot: u8, address: usize) -> (u32, u32, usize) {
        let attachment = self.mappings[task][usize::from(slot)];
        let segment = &self.segments[attachment.segment];
        (
            segment.id as u32,
            segment.meta.key as u32,
            address - attachment.addr,
        )
    }

    pub(super) const EMPTY: Self = Self {
        next_id: 0,
        segments: [Segment::EMPTY; SEGMENTS],
        mappings: [[Attachment::EMPTY; ATTACHMENTS]; LIMIT],
        next: [0; FRAMES],
    };

    fn lookup(&self, id: i32) -> Result<usize, isize> {
        self.segments
            .iter()
            .position(|s| s.head != 0 && s.id == id)
            .ok_or(EINVAL)
    }

    fn get(
        &mut self,
        key: i32,
        size: usize,
        flags: usize,
        pid: u32,
        refs: &mut FramePool,
    ) -> Result<isize, isize> {
        if key != 0 {
            if let Some(seg) = self
                .segments
                .iter()
                .find(|s| s.head != 0 && s.meta.key == key)
            {
                if flags & (IPC_CREAT | IPC_EXCL) == IPC_CREAT | IPC_EXCL {
                    return Err(-17);
                }
                if size > seg.size {
                    return Err(EINVAL);
                }
                let bits = flags as u32;
                seg.meta.require((bits | (bits >> 3) | (bits >> 6)) & 7)?;
                return Ok(seg.id as isize);
            }
            if flags & IPC_CREAT == 0 {
                return Err(-2);
            }
        }
        if size == 0 {
            return Err(EINVAL);
        }
        if flags & SHM_HUGETLB != 0 {
            return Err(-95);
        }
        let id = self.next_id;
        let next_id = id.checked_add(1).ok_or(ENOSPC)?;
        let slot = self
            .segments
            .iter_mut()
            .find(|s| s.head == 0)
            .ok_or(ENOSPC)?;
        let count = size.div_ceil(PAGE);
        if count > refs.free {
            return Err(ENOMEM);
        }
        let mut head = 0;
        // Preflight succeeded; reserve the entire segment before exposing its ID.
        for _ in 0..count {
            let frame = refs.allocate_shared().expect("shmget preflight");
            let index = usize::from(frame) - 1;
            // SAFETY: this frame was free and cannot yet have user mappings.
            unsafe { data(frame).write_bytes(0, PAGE) };
            self.next[index] = head;
            head = frame;
        }
        *slot = Segment {
            id,
            size,
            head,
            creator: pid,
            meta: Metadata::new(key, flags, (0, 0), seconds()),
        };
        self.next_id = next_id;
        Ok(id as isize)
    }

    fn destroy(&mut self, idx: usize, refs: &mut FramePool) {
        let seg = core::mem::replace(&mut self.segments[idx], Segment::EMPTY);
        debug_assert_eq!(seg.meta.nattch, 0);
        let mut frame = seg.head;
        while frame != 0 {
            let i = usize::from(frame) - 1;
            debug_assert_eq!(refs.users(frame), 1);
            refs.release(frame);
            frame = self.next[i];
        }
    }

    fn remove(&mut self, id: i32, refs: &mut FramePool) -> Result<(), isize> {
        let idx = self.lookup(id)?;
        let seg = &mut self.segments[idx];
        seg.meta.key = 0;
        seg.meta.mode |= SHM_DEST;
        if seg.meta.nattch == 0 {
            self.destroy(idx, refs);
        }
        Ok(())
    }

    pub(super) fn allows(&self, task: usize, slot: u8, prot: u8) -> bool {
        // As on an executable shmem mount, mprotect can add PROT_EXEC.
        // SHM_RDONLY keeps VM_MAYWRITE clear for this attachment.
        prot & 2 == 0 || self.mappings[task][slot as usize].writable
    }

    fn drop_mapping(&mut self, task: usize, slot: usize, refs: &mut FramePool) {
        let mapping = core::mem::replace(&mut self.mappings[task][slot], Attachment::EMPTY);
        let seg = &mut self.segments[mapping.segment];
        seg.meta.nattch -= 1;
        seg.meta.dtime = seconds();
        seg.meta.last_pid = mapping.owner;
        if seg.meta.nattch == 0 && seg.meta.mode & SHM_DEST != 0 {
            self.destroy(mapping.segment, refs);
        }
    }

    pub(super) fn unmap_page(&mut self, task: usize, slot: u8, refs: &mut FramePool) {
        let mapping = &mut self.mappings[task][slot as usize];
        mapping.remaining -= 1;
        if mapping.remaining == 0 {
            self.drop_mapping(task, slot as usize, refs);
        }
    }

    pub(super) fn fork(&mut self, parent: usize, child: usize, child_pid: u32) {
        self.mappings[child] = self.mappings[parent];
        for mapping in &mut self.mappings[child] {
            if mapping.remaining != 0 {
                let seg = &mut self.segments[mapping.segment];
                seg.meta.nattch += 1;
                seg.meta.last_pid = mapping.owner;
                seg.meta.atime = seconds();
                mapping.owner = child_pid;
            }
        }
    }

    pub(super) fn discard(&mut self, task: usize, refs: &mut FramePool) {
        for slot in 0..ATTACHMENTS {
            if self.mappings[task][slot].remaining != 0 {
                self.drop_mapping(task, slot, refs);
            }
        }
    }

    pub(super) fn finish(&mut self, refs: &mut FramePool) {
        for idx in 0..SEGMENTS {
            if self.segments[idx].head != 0 {
                self.destroy(idx, refs);
            }
        }
    }
}

fn attach(
    vm: &mut Manager,
    args: [usize; 6],
    pid: u32,
    space: &mut AddressSpace<'_>,
    files: &mut FileState,
) -> Result<isize, isize> {
    let [id, requested, flags, ..] = args;
    let addr = if flags & SHM_RND != 0 {
        requested & !(PAGE - 1)
    } else {
        requested
    };
    if !addr.is_multiple_of(PAGE) || addr == 0 && (requested != 0 || flags & SHM_REMAP != 0) {
        return Err(EINVAL);
    }
    let idx = vm.shm.lookup(id as i32)?;
    let seg = vm.shm.segments[idx];
    let prot =
        1 | if flags & SHM_RDONLY == 0 { 2 } else { 0 } | if flags & SHM_EXEC != 0 { 4 } else { 0 };
    seg.meta
        .require(4 | if prot & 2 != 0 { 2 } else { 0 } | if prot & 4 != 0 { 1 } else { 0 })?;
    let fixed = if addr == 0 {
        0
    } else if flags & SHM_REMAP != 0 {
        MAP_FIXED
    } else {
        MAP_FIXED_NOREPLACE
    };
    let task = vm.active;
    let slot = vm.shm.mappings[task]
        .iter()
        .position(|m| m.remaining == 0)
        .ok_or(ENOMEM)?;
    let count = seg.size.div_ceil(PAGE);
    let value = vm.layouts[task].mmap(
        [
            addr,
            seg.size,
            prot as usize,
            MAP_SHARED | MAP_ANONYMOUS | fixed,
            0,
            0,
        ],
        |range, _, _| {
            // The replacement may cover the last attachment of this marked segment.
            // Publish its new reference immediately before the now-infallible install.
            vm.shm.segments[idx].meta.nattch += 1;
            let mut frames = Frames {
                task,
                refs: &mut vm.refs,
                shm: &mut vm.shm,
            };
            let pages = &mut vm.pages[task];
            vm.locks[task].remove(range.clone());
            pages.reset_range(range.clone(), &mut frames, space, files);
            let mut frame = seg.head;
            for va in range.clone().step_by(PAGE) {
                let backing = Backing::Shm(frame, slot as u8);
                pages.set((va - BASE) / PAGE, backing);
                install(space, va, backing, prot, frames.refs);
                frame = frames.shm.next[usize::from(frame) - 1];
            }
            frames.shm.mappings[task][slot] = Attachment {
                addr: range.start,
                remaining: count,
                owner: pid,
                segment: idx,
                writable: prot & 2 != 0,
            };
            frames.shm.segments[idx].meta.atime = seconds();
            frames.shm.segments[idx].meta.last_pid = pid;
            Ok(())
        },
    );
    if value < 0 {
        Err(if value == -17 { EINVAL } else { value })
    } else {
        Ok(value)
    }
}

// 解除共享内存要从原挂接起点识别整段。一个地址落在共享页内只能证明
// 该页被映射，不能据此把它作为独立的挂接记录移除。
fn detach(vm: &mut Manager, addr: usize, space: &mut AddressSpace<'_>) -> Result<isize, isize> {
    let task = vm.active;
    if !addr.is_multiple_of(PAGE) || !(BASE..BASE + VM_BYTES).contains(&addr) {
        return Err(EINVAL);
    }
    let pages = &mut vm.pages[task];
    // A replaced prefix may leave several attachments with this original base.
    // Select the first surviving page just as shmdt searches surviving VMAs.
    let first = (addr - BASE) / PAGE;
    let slot = pages.slots[first..]
        .iter()
        .find_map(|p| match *p {
            Backing::Shm(_, s) if vm.shm.mappings[task][s as usize].addr == addr => Some(s),
            _ => None,
        })
        .ok_or(EINVAL)?;
    let n = vm.shm.segments[vm.shm.mappings[task][slot as usize].segment]
        .size
        .div_ceil(PAGE);
    for index in first..first + n {
        if matches!(pages.slots[index], Backing::Shm(_, owner) if owner == slot) {
            let va = BASE + index * PAGE;
            // PROT_NONE attachments retain backing without a present leaf.
            let _ = space.unmap_user(va);
            pages.set(index, Backing::Empty);
            vm.locks[task].remove(va..va + PAGE);
            let result = vm.layouts[task].munmap(va, PAGE, |_| {});
            debug_assert_eq!(result, 0);
        }
    }
    vm.shm.drop_mapping(task, slot as usize, &mut vm.refs);
    Ok(0)
}

fn control(id: i32, cmd: i32, addr: usize) -> Result<isize, isize> {
    match cmd {
        0 => with_vm(|vm| vm.shm.remove(id, &mut vm.refs))?,
        1 => {
            // UserMemory may itself translate a page through with_vm.
            let idx = with_vm(|vm| vm.shm.lookup(id))?;
            let mut bytes = [0; 112];
            UserMemory::load(addr, &mut bytes)?;
            with_vm(|vm| vm.shm.segments[idx].meta.set(&bytes, seconds()))?;
        }
        2 => {
            let bytes = with_vm(|vm| -> Result<_, isize> {
                let seg = &vm.shm.segments[vm.shm.lookup(id)?];
                seg.meta.require(4)?;
                Ok(seg.meta.status(seg.size, seg.creator, (0, 0)))
            })?;
            UserMemory::store(addr, &bytes)?;
        }
        _ => return Err(EINVAL),
    }
    Ok(0)
}

/// Waiting threads retain this key after another thread unmaps the address.
pub(in super::super) fn futex_identity(addr: usize) -> Option<(i32, usize)> {
    with_vm(|vm| {
        let page = addr.checked_sub(BASE)? / PAGE;
        let Backing::Shm(_, slot) = vm.pages[vm.active].slots.get(page)? else {
            return None;
        };
        let attachment = vm.shm.mappings[vm.active][usize::from(*slot)];
        let id = vm.shm.segments[attachment.segment].id;
        Some((id, addr - attachment.addr))
    })
}

pub(in super::super) fn syscall(
    id: usize,
    args: [usize; 6],
    pid: usize,
    space: &mut AddressSpace<'_>,
    files: &mut SuiteFiles<'_, '_>,
) -> isize {
    match id {
        194 => with_vm(|vm| {
            vm.shm
                .get(args[0] as i32, args[1], args[2], pid as u32, &mut vm.refs)
        }),
        195 => control(args[0] as i32, args[1] as i32, args[2]),
        196 => with_vm(|vm| attach(vm, args, pid as u32, space, files.descriptors)),
        197 => with_vm(|vm| detach(vm, args[0], space)),
        _ => unreachable!(),
    }
    .unwrap_or_else(|error| error)
}

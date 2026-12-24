// SPDX-License-Identifier: GPL-3.0-only
//! Linux loop block devices (/dev/loop-control and /dev/loop0..3) backed by RAM files.
use super::ram::{self, Ram, RamStorage};
use super::{
    EBADF, EBUSY, EFAULT, EINVAL, ENXIO, EROFS, FIRST_INODE, FileState, MAX_RW_COUNT, Metadata,
    Object, Result, User, ext4, rtc,
};

const ENOSPC: isize = -28;

use core::sync::atomic::{AtomicU64, Ordering};

pub(super) const COUNT: usize = 4;
static WRITE_SECTORS: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];
static WRITE_IOS: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];

pub(super) fn write_stats(idx: usize) -> (u64, u64) {
    if idx < COUNT {
        (
            WRITE_IOS[idx].load(Ordering::Relaxed),
            WRITE_SECTORS[idx].load(Ordering::Relaxed),
        )
    } else {
        (0, 0)
    }
}

fn clear_stats(idx: usize) {
    if idx < COUNT {
        WRITE_IOS[idx].store(0, Ordering::Relaxed);
        WRITE_SECTORS[idx].store(0, Ordering::Relaxed);
    }
}

fn record_write(idx: usize, sectors: u64) {
    if idx < COUNT && sectors != 0 {
        WRITE_IOS[idx].fetch_add(1, Ordering::Relaxed);
        WRITE_SECTORS[idx].fetch_add(sectors, Ordering::Relaxed);
    }
}
pub(super) const SLOTS: usize = COUNT + 1;
pub(super) const CONTROL: u32 = rtc::URANDOM - 1;
pub(super) const FIRST: u32 = CONTROL - COUNT as u32;

const LOOP_MAJOR: u32 = 7;
const MISC_MAJOR: u32 = 10;
const LOOP_CONTROL_MINOR: u32 = 237;

const LOOP_SET_FD: u32 = 0x4c00;
const LOOP_CLR_FD: u32 = 0x4c01;
const LOOP_SET_STATUS: u32 = 0x4c02;
const LOOP_GET_STATUS: u32 = 0x4c03;
const LOOP_SET_STATUS64: u32 = 0x4c04;
const LOOP_GET_STATUS64: u32 = 0x4c05;
const LOOP_SET_CAPACITY: u32 = 0x4c07;
const LOOP_SET_DIRECT_IO: u32 = 0x4c08;
const LOOP_SET_BLOCK_SIZE: u32 = 0x4c09;
const LOOP_CONFIGURE: u32 = 0x4c0a;

const LOOP_CTL_ADD: u32 = 0x4c80;
const LOOP_CTL_REMOVE: u32 = 0x4c81;
const LOOP_CTL_GET_FREE: u32 = 0x4c82;

const BLKROSET: u32 = 0x125d;
const BLKROGET: u32 = 0x125e;
const BLKRRPART: u32 = 0x125f;
const BLKGETSIZE: u32 = 0x1260;
const BLKFLSBUF: u32 = 0x1261;
const BLKSSZGET: u32 = 0x1268;
const BLKDISCARD: u32 = 0x1277;
const BLKBSZGET: u32 = 0x8008_1270;
const BLKGETSIZE64: u32 = 0x8008_1272;

const LO_FLAGS_READ_ONLY: u32 = 1;
const LO_FLAGS_AUTOCLEAR: u32 = 4;
const LO_NAME_SIZE: usize = 64;
const LOOP_INFO64_SIZE: usize = 232;
const LOOP_CONFIG_SIZE: usize = 304;

const NAMES: [&[u8]; COUNT] = [b"loop0", b"loop1", b"loop2", b"loop3"];
const PATHS: [&[u8]; COUNT] = [b"/dev/loop0", b"/dev/loop1", b"/dev/loop2", b"/dev/loop3"];

fn encode_rdev(major: u32, minor: u32) -> u32 {
    (minor & 0xff) | ((major & 0xfff) << 8) | ((minor & !0xff) << 12)
}

pub(super) fn contains(inode: u32) -> bool {
    (FIRST..=CONTROL).contains(&inode)
}

pub(super) fn is_loop(inode: u32) -> bool {
    (FIRST..CONTROL).contains(&inode)
}

pub(super) fn loop_index(inode: u32) -> Option<usize> {
    is_loop(inode).then(|| (inode - FIRST) as usize)
}

pub(super) fn find_block(number: (u32, u32)) -> Option<u32> {
    if number.0 == LOOP_MAJOR && (number.1 as usize) < COUNT {
        Some(FIRST + number.1)
    } else {
        None
    }
}

pub(super) fn find_char(number: (u32, u32)) -> Option<u32> {
    (number == (MISC_MAJOR, LOOP_CONTROL_MINOR)).then_some(CONTROL)
}

pub(super) fn path(inode: u32) -> Option<&'static [u8]> {
    if inode == CONTROL {
        Some(b"/dev/loop-control")
    } else {
        loop_index(inode).map(|idx| PATHS[idx])
    }
}

pub(super) fn entries(out: &mut [Option<rtc::DeviceEntry>]) {
    debug_assert_eq!(out.len(), SLOTS);
    out[0] = Some((CONTROL, 2, b"loop-control"));
    for (i, slot) in out[1..].iter_mut().enumerate() {
        *slot = Some((FIRST + i as u32, 6, NAMES[i]));
    }
}

pub(super) fn metadata(inode: u32) -> Option<Metadata> {
    if inode == CONTROL {
        Some(Metadata {
            mode: 0o020600,
            rdev: encode_rdev(MISC_MAJOR, LOOP_CONTROL_MINOR),
            ..rtc::metadata(inode)
        })
    } else {
        let minor = loop_index(inode)? as u32;
        Some(Metadata {
            mode: 0o060600,
            rdev: encode_rdev(LOOP_MAJOR, minor),
            ..rtc::metadata(inode)
        })
    }
}

#[derive(Clone, Copy)]
struct LoopSlot {
    #[cfg(any(test, feature = "ltp-job-groups"))]
    scratch: super::job_tmp::Scratch,
    backing: Option<u32>,
    offset: u64,
    sizelimit: u64,
    flags: u32,
    block_size: u32,
    file_name: [u8; LO_NAME_SIZE],
}

impl LoopSlot {
    const EMPTY: Self = Self {
        #[cfg(any(test, feature = "ltp-job-groups"))]
        scratch: super::job_tmp::Scratch::Inactive,
        backing: None,
        offset: 0,
        sizelimit: 0,
        flags: 0,
        block_size: 512,
        file_name: [0; LO_NAME_SIZE],
    };

    fn effective_size(&self, ram: &Ram) -> u64 {
        let Some(inode) = self.backing else {
            return 0;
        };
        let backing_size = ram.metadata(inode).map_or(0, |meta| meta.size);
        let available = backing_size.saturating_sub(self.offset);
        let limited = if self.sizelimit != 0 {
            available.min(self.sizelimit)
        } else {
            available
        };
        limited & !511
    }

    fn read_only(&self) -> bool {
        self.flags & LO_FLAGS_READ_ONLY != 0
    }
}

pub(super) struct LoopDevices {
    slots: [LoopSlot; COUNT],
}

impl LoopDevices {
    pub(super) const fn new() -> Self {
        Self {
            slots: [LoopSlot::EMPTY; COUNT],
        }
    }

    pub(super) fn reset(&mut self) {
        self.slots = [LoopSlot::EMPTY; COUNT];
        for i in 0..COUNT {
            clear_stats(i);
        }
    }

    pub(super) fn uses_inode(&self, inode: u32) -> bool {
        self.slots.iter().any(|slot| slot.backing == Some(inode))
    }

    pub(super) fn uses_any(&self, pred: impl Fn(u32) -> bool) -> bool {
        self.slots
            .iter()
            .any(|slot| slot.backing.is_some_and(&pred))
    }

    pub(super) fn is_bound(&self, device: u32) -> bool {
        loop_index(device).is_some_and(|i| self.slots[i].backing.is_some())
    }

    pub(super) fn writable(&self, device: u32) -> bool {
        if device == CONTROL {
            return true;
        }
        loop_index(device).is_some_and(|i| !self.slots[i].read_only())
    }

    pub(super) fn capacity(&self, device: u32, ram: &Ram) -> Option<u64> {
        let idx = loop_index(device)?;
        Some(self.slots[idx].effective_size(ram))
    }

    pub(super) fn disk(&self, device: u32, ram: &'static RamStorage) -> Result<LoopDisk> {
        let idx = loop_index(device).ok_or(ENXIO)?;
        let slot = self.slots[idx];
        let inode = slot.backing.ok_or(ENXIO)?;
        let size = slot.effective_size(&ram.borrow());
        if size == 0 {
            return Err(ENXIO);
        }
        Ok(LoopDisk {
            ram,
            idx,
            inode,
            offset: slot.offset,
            size,
            writable: !slot.read_only(),
        })
    }

    pub(super) fn autoclear(&mut self, device: u32) -> Option<u32> {
        let idx = loop_index(device)?;
        if self.slots[idx].backing.is_some() && self.slots[idx].flags & LO_FLAGS_AUTOCLEAR != 0 {
            let backing = self.slots[idx].backing;
            self.slots[idx] = LoopSlot::EMPTY;
            return backing;
        }
        None
    }
}

pub(super) struct LoopDisk {
    ram: &'static RamStorage,
    idx: usize,
    inode: u32,
    offset: u64,
    size: u64,
    writable: bool,
}

impl LoopDisk {
    pub(super) fn file_cache(&self) -> ram::LoopCache {
        ram::LoopCache {
            ram: self.ram,
            index: self.idx,
            backing: self.inode,
        }
    }
}

impl ext4::ReadAt for LoopDisk {
    fn size_bytes(&self) -> u64 {
        self.size
    }

    fn read_at(&mut self, offset: u64, output: &mut [u8]) -> core::result::Result<(), ext4::Error> {
        let end = offset
            .checked_add(output.len() as u64)
            .ok_or(ext4::Error::Io)?;
        if end > self.size {
            return Err(ext4::Error::Io);
        }
        let read = self
            .ram
            .borrow()
            .read(self.inode, self.offset + offset, output)
            .map_err(|_| ext4::Error::Io)?;
        if read < output.len() {
            output[read..].fill(0);
        }
        Ok(())
    }

    fn can_write(&self) -> bool {
        self.writable
    }

    fn write_sector(
        &mut self,
        sector: u64,
        data: &[u8; 512],
    ) -> core::result::Result<(), ext4::Error> {
        if !self.writable {
            return Err(ext4::Error::Io);
        }
        let byte_offset = sector.checked_mul(512).ok_or(ext4::Error::Io)?;
        if byte_offset
            .checked_add(512)
            .is_none_or(|end| end > self.size)
        {
            return Err(ext4::Error::Io);
        }
        let mut ram = self.ram.borrow_mut();
        let saved = ram.set_current_memcg(0);
        ram.invalidate_loop_aliases(self.inode, Some(self.idx));
        let result = ram.write_sparse(self.inode, self.offset + byte_offset, data);
        ram.set_current_memcg(saved);
        if result != Ok(data.len()) {
            return Err(ext4::Error::Io);
        }
        record_write(self.idx, 1);
        Ok(())
    }

    fn flush(&mut self) -> core::result::Result<(), ext4::Error> {
        Ok(())
    }
}

fn copy_name(dst: &mut [u8; LO_NAME_SIZE], src: &[u8]) {
    dst.fill(0);
    let len = src
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(src.len())
        .min(LO_NAME_SIZE - 1);
    dst[..len].copy_from_slice(&src[..len]);
}

impl FileState {
    pub(super) fn loop_ioctl<U: User>(&mut self, dev: u32, cmd: u32, arg: usize) -> Result<usize> {
        if dev == CONTROL {
            return match cmd {
                LOOP_CTL_GET_FREE => self
                    .loops
                    .slots
                    .iter()
                    .position(|slot| slot.backing.is_none())
                    .ok_or(ENOSPC),
                LOOP_CTL_ADD => {
                    let minor = arg as i32;
                    if minor < 0 || minor as usize >= COUNT {
                        return Err(EINVAL);
                    }
                    Err(super::EEXIST)
                }
                LOOP_CTL_REMOVE => {
                    let minor = arg as i32;
                    if minor < 0 || minor as usize >= COUNT {
                        return Err(EINVAL);
                    }
                    if self.loops.slots[minor as usize].backing.is_some() {
                        return Err(EBUSY);
                    }
                    Ok(0)
                }
                _ => Err(-25), // ENOTTY
            };
        }
        let idx = loop_index(dev).ok_or(ENXIO)?;
        match cmd {
            LOOP_SET_FD => self.loop_attach(idx, arg as i32, None),
            LOOP_CONFIGURE => {
                let mut buf = [0u8; LOOP_CONFIG_SIZE];
                U::load(arg, &mut buf)?;
                let fd = u32::from_le_bytes(buf[0..4].try_into().unwrap()) as i32;
                let block_size = u32::from_le_bytes(buf[4..8].try_into().unwrap());
                let info: [u8; LOOP_INFO64_SIZE] = buf[8..8 + LOOP_INFO64_SIZE].try_into().unwrap();
                self.loop_attach(idx, fd, Some((block_size, info)))
            }
            LOOP_CLR_FD => {
                let Some(backing) = self.loops.slots[idx].backing else {
                    return Err(ENXIO);
                };
                if self.blocks.overlaps_mount(dev) {
                    self.loops.slots[idx].flags |= LO_FLAGS_AUTOCLEAR;
                    return Ok(0);
                }
                self.loops.slots[idx] = LoopSlot::EMPTY;
                clear_stats(idx);
                self.collect(backing);
                self.reap_detached();
                Ok(0)
            }
            LOOP_GET_STATUS64 => {
                let slot = self.loops.slots[idx];
                let Some(inode) = slot.backing else {
                    return Err(ENXIO);
                };
                let mut buf = [0u8; LOOP_INFO64_SIZE];
                buf[8..16].copy_from_slice(&u64::from(inode).to_le_bytes());
                buf[24..32].copy_from_slice(&slot.offset.to_le_bytes());
                buf[32..40].copy_from_slice(&slot.sizelimit.to_le_bytes());
                buf[40..44].copy_from_slice(&(idx as u32).to_le_bytes());
                buf[52..56].copy_from_slice(&slot.flags.to_le_bytes());
                buf[56..56 + LO_NAME_SIZE].copy_from_slice(&slot.file_name);
                U::store(arg, &buf)?;
                Ok(0)
            }
            LOOP_SET_STATUS64 => {
                if self.loops.slots[idx].backing.is_none() {
                    return Err(ENXIO);
                }
                let mut buf = [0u8; LOOP_INFO64_SIZE];
                U::load(arg, &mut buf)?;
                self.apply_loop_info64(idx, &buf);
                Ok(0)
            }
            LOOP_GET_STATUS => {
                let slot = self.loops.slots[idx];
                let Some(inode) = slot.backing else {
                    return Err(ENXIO);
                };
                // Linux asm-generic LP64 struct loop_info (160 bytes; __kernel_old_dev_t is u32).
                let mut buf = [0u8; 160];
                buf[0..4].copy_from_slice(&(idx as i32).to_le_bytes());
                buf[8..16].copy_from_slice(&u64::from(inode).to_le_bytes());
                buf[20..24].copy_from_slice(&(slot.offset as i32).to_le_bytes());
                buf[32..36].copy_from_slice(&(slot.flags as i32).to_le_bytes());
                buf[36..36 + LO_NAME_SIZE].copy_from_slice(&slot.file_name);
                U::store(arg, &buf)?;
                Ok(0)
            }
            LOOP_SET_STATUS => {
                let backing = self.loops.slots[idx].backing.ok_or(ENXIO)?;
                let mut buf = [0u8; 160];
                U::load(arg, &mut buf)?;
                let offset = i32::from_le_bytes(buf[20..24].try_into().unwrap());
                if offset < 0 {
                    return Err(EINVAL);
                }
                let flags = u32::from_le_bytes(buf[32..36].try_into().unwrap());
                let ro = self.loops.slots[idx].flags & LO_FLAGS_READ_ONLY;
                self.ram.borrow_mut().invalidate_loop_aliases(backing, None);
                self.loops.slots[idx].offset = offset as u64;
                self.loops.slots[idx].flags = ro | (flags & !LO_FLAGS_READ_ONLY);
                copy_name(
                    &mut self.loops.slots[idx].file_name,
                    &buf[36..36 + LO_NAME_SIZE],
                );
                Ok(0)
            }
            LOOP_SET_CAPACITY | LOOP_SET_DIRECT_IO => {
                if self.loops.slots[idx].backing.is_none() {
                    return Err(ENXIO);
                }
                Ok(0)
            }
            LOOP_SET_BLOCK_SIZE => {
                let bs = arg as u32;
                if bs < 512 || bs > ram::BLOCK as u32 || !bs.is_power_of_two() {
                    return Err(EINVAL);
                }
                if self.loops.slots[idx].backing.is_none() {
                    return Err(ENXIO);
                }
                self.loops.slots[idx].block_size = bs;
                Ok(0)
            }
            BLKGETSIZE => {
                let bytes = self.loops.slots[idx].effective_size(&self.ram.borrow());
                U::store(arg, &(bytes / 512).to_le_bytes())?;
                Ok(0)
            }
            BLKGETSIZE64 => {
                let bytes = self.loops.slots[idx].effective_size(&self.ram.borrow());
                U::store(arg, &bytes.to_le_bytes())?;
                Ok(0)
            }
            BLKSSZGET => {
                U::store(arg, &self.loops.slots[idx].block_size.to_le_bytes())?;
                Ok(0)
            }
            BLKBSZGET => {
                U::store(arg, &(ram::BLOCK as u64).to_le_bytes())?;
                Ok(0)
            }
            BLKROGET => {
                let ro = u32::from(self.loops.slots[idx].read_only());
                U::store(arg, &ro.to_le_bytes())?;
                Ok(0)
            }
            BLKROSET => {
                let mut raw = [0u8; 4];
                U::load(arg, &mut raw)?;
                let val = i32::from_le_bytes(raw);
                if val != 0 {
                    self.loops.slots[idx].flags |= LO_FLAGS_READ_ONLY;
                } else {
                    self.loops.slots[idx].flags &= !LO_FLAGS_READ_ONLY;
                }
                Ok(0)
            }
            BLKFLSBUF | BLKRRPART | BLKDISCARD => Ok(0),
            _ => Err(-25), // ENOTTY
        }
    }

    fn apply_loop_info64(&mut self, idx: usize, buf: &[u8; LOOP_INFO64_SIZE]) {
        let offset = u64::from_le_bytes(buf[24..32].try_into().unwrap());
        let sizelimit = u64::from_le_bytes(buf[32..40].try_into().unwrap());
        let flags = u32::from_le_bytes(buf[52..56].try_into().unwrap());
        let ro = self.loops.slots[idx].flags & LO_FLAGS_READ_ONLY;
        if let Some(backing) = self.loops.slots[idx].backing {
            self.ram.borrow_mut().invalidate_loop_aliases(backing, None);
        }
        self.loops.slots[idx].offset = offset;
        self.loops.slots[idx].sizelimit = sizelimit;
        self.loops.slots[idx].flags = ro | (flags & !LO_FLAGS_READ_ONLY);
        if buf[56] != 0 {
            copy_name(
                &mut self.loops.slots[idx].file_name,
                &buf[56..56 + LO_NAME_SIZE],
            );
        }
    }

    fn loop_attach(
        &mut self,
        idx: usize,
        fd: i32,
        config: Option<(u32, [u8; LOOP_INFO64_SIZE])>,
    ) -> Result<usize> {
        if self.loops.slots[idx].backing.is_some() {
            return Err(EBUSY);
        }
        if fd < 0 {
            return Err(EBADF);
        }
        let (file_slot, file) = self.open_file(fd as usize)?;
        if file.flags & super::O_PATH != 0 {
            return Err(EBADF);
        }
        let Object::Node(inode) = file.object else {
            return Err(EINVAL);
        };
        if inode < FIRST_INODE || self.is_cgroup(inode) {
            return Err(EINVAL);
        }
        let meta = self.ram.borrow().metadata(inode)?;
        if !meta.is_file() {
            return Err(EINVAL);
        }
        let ro = (file.flags & 3) == 0;
        let mut slot = LoopSlot {
            #[cfg(any(test, feature = "ltp-job-groups"))]
            scratch: match self.processes[self.active].scratch {
                tmp @ super::job_tmp::Scratch::Directory { root, .. }
                    if self.ram.borrow().in_subtree(root, inode) =>
                {
                    tmp
                }
                _ => super::job_tmp::Scratch::Inactive,
            },
            backing: Some(inode),
            offset: 0,
            sizelimit: 0,
            flags: if ro { LO_FLAGS_READ_ONLY } else { 0 },
            block_size: 512,
            file_name: [0; LO_NAME_SIZE],
        };
        let open_name = self.open_names[file_slot];
        if open_name.len != 0 {
            copy_name(
                &mut slot.file_name,
                &open_name.name[..usize::from(open_name.len)],
            );
        }
        if let Some((block_size, ref info)) = config {
            if block_size != 0 {
                if block_size < 512
                    || block_size > ram::BLOCK as u32
                    || !block_size.is_power_of_two()
                {
                    return Err(EINVAL);
                }
                slot.block_size = block_size;
            }
            self.loops.slots[idx] = slot;
            self.apply_loop_info64(idx, info);
        } else {
            self.loops.slots[idx] = slot;
        }
        clear_stats(idx);
        Ok(0)
    }

    pub(super) fn loop_seek(
        &self,
        dev: u32,
        current: u64,
        delta: i64,
        whence: usize,
    ) -> Result<u64> {
        let size = self.loops.capacity(dev, &self.ram.borrow()).ok_or(ENXIO)?;
        let base = match whence {
            0 => 0,
            1 => current,
            2 => size,
            _ => return Err(EINVAL),
        };
        base.checked_add_signed(delta)
            .filter(|&n| n <= size && n <= i64::MAX as u64)
            .ok_or(EINVAL)
    }

    pub(super) fn loop_transfer<U: User>(
        &self,
        dev: u32,
        position: u64,
        ptr: usize,
        len: usize,
        write: bool,
    ) -> Result<usize> {
        let idx = loop_index(dev).ok_or(ENXIO)?;
        let slot = self.loops.slots[idx];
        let Some(inode) = slot.backing else {
            return if write { Err(ENOSPC) } else { Ok(0) };
        };
        if write && self.blocks.mounted == Some(dev) {
            return Err(EBUSY);
        }
        if write && slot.read_only() {
            return Err(EROFS);
        }
        let size = slot.effective_size(&self.ram.borrow());
        if len == 0 {
            return Ok(0);
        }
        if position >= size {
            return if write { Err(ENOSPC) } else { Ok(0) };
        }
        let len = len.min(MAX_RW_COUNT).min((size - position) as usize);
        let mut buf = [0u8; ram::BLOCK];
        let mut done = 0;
        while done < len {
            let chunk = (len - done).min(buf.len());
            let addr = ptr.checked_add(done).ok_or(EFAULT)?;
            let off = slot.offset + position + done as u64;
            let step = if write {
                U::load(addr, &mut buf[..chunk]).and_then(|()| {
                    let mut ram = self.ram.borrow_mut();
                    let saved = ram.set_current_memcg(0);
                    ram.invalidate_loop_aliases(inode, None);
                    let res = ram.write_sparse(inode, off, &buf[..chunk]);
                    ram.set_current_memcg(saved);
                    res
                })
            } else {
                self.ram
                    .borrow()
                    .read(inode, off, &mut buf[..chunk])
                    .and_then(|n| {
                        if n < chunk {
                            buf[n..chunk].fill(0);
                        }
                        U::store(addr, &buf[..chunk]).map(|()| chunk)
                    })
            };
            match step {
                Ok(n) => done += n,
                Err(error) => return if done == 0 { Err(error) } else { Ok(done) },
            }
        }
        if write && done != 0 {
            record_write(idx, (done as u64).div_ceil(512));
        }
        Ok(done)
    }

    // Never arm autoclear at initial bind: mkfs may close and reopen the fd.
    // Request teardown only when the entire owning job has exited.
    #[cfg(any(test, feature = "ltp-job-groups"))]
    pub(super) fn retire_scratch_loops(&mut self, owner: super::job_tmp::Scratch, root: u32) {
        for idx in 0..COUNT {
            let slot = self.loops.slots[idx];
            if slot.scratch != owner {
                continue;
            }
            let Some(inode) = slot.backing else { continue };
            if !self.ram.borrow().in_subtree(root, inode) {
                continue;
            }
            let dev = FIRST + idx as u32;
            if self.blocks.overlaps_mount(dev)
                || self.files[..self.open_end]
                    .iter()
                    .flatten()
                    .any(|file| file.device == Some(dev))
            {
                continue;
            }
            self.loops.slots[idx] = LoopSlot::EMPTY;
            clear_stats(idx);
            self.collect(inode);
        }
    }

    // 关闭一个设备描述符未必能触发自动解绑。已挂载的卷仍需通过该设备
    // 读取后备文件，必须在挂载占用与打开引用都解除后再考虑释放。
    pub(super) fn maybe_autoclear_loop(&mut self, dev: u32) {
        // 挂载和打开的设备都可能持有后端。自动解绑后再尝试回收此前被阻塞的分离挂载。
        if !is_loop(dev) || self.blocks.overlaps_mount(dev) {
            return;
        }
        if self
            .files
            .iter()
            .flatten()
            .any(|file| file.device == Some(dev))
        {
            return;
        }
        if let Some(backing) = self.loops.autoclear(dev) {
            self.collect(backing);
            self.reap_detached();
        }
    }
}

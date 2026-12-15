// SPDX-License-Identifier: GPL-3.0-only
//! Linux eventfd2 64-bit event counter descriptors.
use super::pipe::{IoError, IoResult};
use super::{
    EAGAIN, EINVAL, ENFILE, FileState, Metadata, O_CLOEXEC, O_NONBLOCK, Object, POLLERR, POLLIN,
    POLLOUT, POLLRDNORM, POLLWRNORM, Result, User,
};

const SLOTS: usize = 128;
pub(super) const FIRST_INODE: u32 = super::PIPE_FIRST_INODE - SLOTS as u32;

const EFD_SEMAPHORE: usize = 0x1;
const EFD_NONBLOCK: usize = O_NONBLOCK;
const EFD_CLOEXEC: usize = O_CLOEXEC;

#[derive(Clone, Copy)]
struct Slot {
    read_epoch: u64,
    used: bool,
    semaphore: bool,
    counter: u64,
}

impl Slot {
    const EMPTY: Self = Self {
        used: false,
        semaphore: false,
        counter: 0,
        read_epoch: 0,
    };
}

pub(super) struct EventFds {
    slots: [Slot; SLOTS],
}

impl EventFds {
    pub(super) const fn new() -> Self {
        Self {
            slots: [Slot::EMPTY; SLOTS],
        }
    }

    pub(super) fn reset(&mut self) {
        self.slots.fill(Slot::EMPTY);
    }

    pub(super) fn open(&mut self, initval: u32, semaphore: bool) -> Result<usize> {
        let index = self
            .slots
            .iter()
            .position(|slot| !slot.used)
            .ok_or(ENFILE)?;
        self.slots[index] = Slot {
            used: true,
            semaphore,
            counter: u64::from(initval),
            read_epoch: 0,
        };
        Ok(index)
    }

    pub(super) fn close(&mut self, index: usize) {
        self.slots[index] = Slot::EMPTY;
    }

    pub(super) fn counter(&self, index: usize) -> u64 {
        self.slots[index].counter
    }

    pub(super) fn read_epoch(&self, index: usize) -> u64 {
        self.slots[index].read_epoch
    }

    pub(super) fn events(&self, index: usize) -> (u16, u16) {
        let counter = self.slots[index].counter;
        let mut ready = 0u16;
        let mut always = 0u16;
        if counter > 0 {
            ready |= POLLIN | POLLRDNORM;
        }
        if counter < u64::MAX - 1 {
            ready |= POLLOUT | POLLWRNORM;
        }
        if counter == u64::MAX {
            always |= POLLERR;
        }
        (ready, always)
    }

    pub(super) fn metadata(index: usize) -> Metadata {
        Metadata {
            inode: FIRST_INODE + index as u32,
            mode: 0o000600,
            size: 0,
            uid: 0,
            gid: 0,
            rdev: 0,
            links: 1,
            blocks: 0,
            atime: (0, 0),
            mtime: (0, 0),
            ctime: (0, 0),
        }
    }
}

impl FileState {
    pub(super) fn eventfd2<U: User>(&mut self, initval: u32, flags: usize) -> Result<usize> {
        let known = EFD_SEMAPHORE | EFD_NONBLOCK | EFD_CLOEXEC;
        if flags & !known != 0 {
            return Err(EINVAL);
        }
        let fd = self.next_open_fd::<U>()?;
        let index = self.eventfds.open(initval, flags & EFD_SEMAPHORE != 0)?;
        let open_flags = 2 | (flags & (O_NONBLOCK | O_CLOEXEC));
        self.install(fd, Object::EventFd(index), open_flags);
        Ok(fd)
    }

    pub(super) fn eventfd_io<U: User>(
        &mut self,
        index: usize,
        ptr: usize,
        len: usize,
        write: bool,
        nonblock: bool,
    ) -> IoResult {
        if len < 8 {
            return Err(EINVAL.into());
        }
        if write {
            let mut raw = [0u8; 8];
            U::load(ptr, &mut raw)?;
            let add = u64::from_le_bytes(raw);
            if add == u64::MAX {
                return Err(EINVAL.into());
            }
            let slot = &mut self.eventfds.slots[index];
            if u64::MAX - 1 - slot.counter < add {
                return Err(if nonblock {
                    EAGAIN.into()
                } else {
                    IoError::WouldBlock
                });
            }
            slot.counter += add;
            self.pipes.generation = self.pipes.generation.wrapping_add(1);
            self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
            slot.read_epoch = slot.read_epoch.wrapping_add(1);
            Ok(8)
        } else {
            let slot = self.eventfds.slots[index];
            if slot.counter == 0 {
                return Err(if nonblock {
                    EAGAIN.into()
                } else {
                    IoError::WouldBlock
                });
            }
            let value = if slot.semaphore { 1 } else { slot.counter };
            // Validate and write to userspace before mutating the counter.
            U::store(ptr, &value.to_le_bytes())?;
            self.eventfds.slots[index].counter -= value;
            self.pipes.generation = self.pipes.generation.wrapping_add(1);
            self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
            Ok(8)
        }
    }
}

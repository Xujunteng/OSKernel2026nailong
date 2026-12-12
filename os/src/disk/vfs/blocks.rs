// SPDX-License-Identifier: GPL-3.0-only
//! VFS identities are reserved here, but exposed only for registered volumes.
use super::{Metadata, ReadAt, rtc};
#[cfg(target_arch = "riscv64")]
use crate::disk::{BlockHandle as Disk, block, open_block};
#[cfg(target_arch = "loongarch64")]
use crate::la_disk::{Disk, block, open_block};
#[cfg(test)]
use crate::{BlockImage as Disk, block};
use core::cell::RefCell;

pub(super) const COUNT: usize = 10;
pub(super) const FIRST: u32 = rtc::URANDOM - COUNT as u32;
const PATHS: [&[u8]; COUNT] = [
    b"/dev/vda",
    b"/dev/vda1",
    b"/dev/vda2",
    b"/dev/vda3",
    b"/dev/vda4",
    b"/dev/vdb",
    b"/dev/vdb1",
    b"/dev/vdb2",
    b"/dev/vdb3",
    b"/dev/vdb4",
];
type Volume = block::Volume<Disk>;
pub(super) struct Blocks {
    slots: [Option<RefCell<Volume>>; COUNT],
}
impl Blocks {
    pub(super) const fn new() -> Self {
        Self {
            slots: [const { None }; COUNT],
        }
    }
    pub(super) fn discover(&mut self) {
        #[cfg(not(test))]
        for (base, unit) in [(0, block::Unit::Primary), (5, block::Unit::Auxiliary)] {
            for part in 0..5 {
                match open_block(unit, part) {
                    Ok(volume) => self.slots[base + part] = Some(RefCell::new(volume)),
                    Err(_) if part == 0 => break,
                    Err(_) => continue,
                }
            }
        }
    }
    fn volume(&self, inode: u32) -> Option<&RefCell<Volume>> {
        self.slots.get(inode.checked_sub(FIRST)? as usize)?.as_ref()
    }
    pub(super) fn path(&self, inode: u32) -> Option<&'static [u8]> {
        self.volume(inode)?;
        Some(PATHS[(inode - FIRST) as usize])
    }
    pub(super) fn entries(&self, out: &mut [Option<rtc::DeviceEntry>]) {
        for (i, slot) in out.iter_mut().enumerate() {
            let inode = FIRST + i as u32;
            *slot = self.path(inode).map(|path| (inode, 6, &path[5..]));
        }
    }
    pub(super) fn find(&self, number: (u32, u32)) -> Option<u32> {
        self.slots
            .iter()
            .position(|slot| {
                slot.as_ref().is_some_and(|v| {
                    let n = v.borrow().info().number;
                    (n.major, n.minor) == number
                })
            })
            .map(|i| FIRST + i as u32)
    }
    pub(super) fn writable(&self, inode: u32) -> bool {
        inode >= FIRST + 5 && self.volume(inode).is_some_and(|v| v.borrow().can_write())
    }
    pub(super) fn metadata(&self, inode: u32) -> Option<Metadata> {
        let number = self.volume(inode)?.borrow().info().number;
        Some(Metadata {
            mode: if self.writable(inode) {
                0o060600
            } else {
                0o060400
            },
            rdev: number.encoded(),
            ..rtc::metadata(inode)
        })
    }
}

#[cfg(test)]
impl super::FileState {
    pub(crate) fn register_image(
        &mut self,
        unit: block::Unit,
        part: usize,
        image: Disk,
    ) -> Result<(), crate::ext4::Error> {
        let volume = block::Volume::open(image, unit, part)?;
        self.blocks.slots[unit.index() * 5 + part] = Some(RefCell::new(volume));
        Ok(())
    }
}

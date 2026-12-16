// SPDX-License-Identifier: GPL-3.0-only
//! The Linux asm-generic LP64 statfs ABI shared by RISC-V and LoongArch.
use super::{
    Ext4, FIRST_INODE, FileState, ReadAt, Result, User, errno, ext2, ext4, fat, overlay, procfs,
};

impl FileState {
    pub(super) fn fsid_for(&self, inode: u32) -> u64 {
        if fat::contains(inode) {
            self.mount.borrow().fsid()
        } else if ext2::contains(inode) {
            self.ext2_mount.borrow().fsid()
        } else if overlay::contains(inode) {
            let ovl = self.overlay.borrow();
            ovl.mount_for_inode(inode)
                .map_or(0, |m| (u64::from(m.id) << 32) | u64::from(m.root))
        } else if let Some(mount) = self.tmpfs_for(inode) {
            self.ram.borrow().mount_usage(mount.root).fsid
        } else if procfs::is_proc(inode) {
            0
        } else if inode >= FIRST_INODE {
            self.ram.borrow().mount_usage(0).fsid
        } else {
            0
        }
    }

    pub(super) fn statfs<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        path: super::PathRef,
        output: usize,
    ) -> Result<usize> {
        if path.mount == super::fs_context::ANON_MOUNT {
            return anonymous::<U>(output);
        }
        let inode = path.inode;
        let (magic, block_size, usage, read_only) = if fat::contains(inode) {
            let mount = self.mount.borrow();
            let (size, usage) = mount.statfs(&mut self.fat_media()?)?;
            (0x4d44_u64, size, usage, !mount.writable())
        } else if ext2::contains(inode) {
            let mount = self.ext2_mount.borrow();
            let info = mount.statfs()?;
            let usage = ext4::SpaceUsage {
                blocks: info.blocks,
                free_blocks: info.free_blocks,
                available_blocks: info.avail_blocks,
                inodes: info.inodes,
                free_inodes: info.free_inodes,
                fsid: info.fsid,
            };
            (
                u64::from(ext2::SUPER_MAGIC),
                info.block_size,
                usage,
                !mount.writable(),
            )
        } else if overlay::contains(inode) {
            let (mount_id, mount_root, upper_root, read_only) = {
                let ovl = self.overlay.borrow();
                let mount = ovl.mount_for_inode(inode).ok_or(super::ENOENT)?;
                (mount.id, mount.root, mount.upper_root, mount.read_only)
            };
            let (bsize, mut usage) = if ext2::contains(upper_root) {
                let info = self.ext2_mount.borrow().statfs()?;
                (
                    info.block_size,
                    ext4::SpaceUsage {
                        blocks: info.blocks,
                        free_blocks: info.free_blocks,
                        available_blocks: info.avail_blocks,
                        inodes: info.inodes,
                        free_inodes: info.free_inodes,
                        fsid: info.fsid,
                    },
                )
            } else {
                let ram_root = self.ram.borrow().mount_root(upper_root);
                (4096, self.ram.borrow().mount_usage(ram_root))
            };
            usage.fsid = (u64::from(mount_id) << 32) | u64::from(mount_root);
            (0x794c_7630, bsize, usage, read_only)
        } else if let Some(mount) = self.tmpfs_for(inode) {
            if let Some(h) = self.cgroups.hierarchy(mount.root) {
                let usage = ext4::SpaceUsage {
                    fsid: self.fsid_for(inode),
                    ..Default::default()
                };
                (h.magic(), 4096, usage, mount.read_only)
            } else {
                (
                    0x0102_1994,
                    4096,
                    self.ram.borrow().mount_usage(mount.root),
                    mount.read_only,
                )
            }
        } else if procfs::is_proc(inode) {
            (0x9fa0, 4096, ext4::SpaceUsage::default(), true)
        } else if inode >= FIRST_INODE {
            (0xef53, 4096, self.ram.borrow().mount_usage(0), false)
        } else {
            (0xef53, 4096, fs.space_usage().map_err(errno)?, true)
        };
        let flags = self.mount_flags(path.mount);
        // ST_NOSUID/NODEV/NOEXEC/NOATIME/NODIRATIME share the MS_* bit values.
        let mut status = flags & (2 | 4 | 8 | 1024 | 2048);
        if self.nosymfollow(path.mount) {
            status |= 8192;
        }
        if flags & super::mount::MS_RELATIME != 0 {
            status |= 4096;
        }
        if read_only || self.check_mount_write(path.mount).is_err() {
            status |= 1;
        }
        write::<U>(output, magic, block_size, usage, status as u64)
    }
}

pub(super) fn anonymous<U: User>(output: usize) -> Result<usize> {
    write::<U>(output, 0x0904_1934, 4096, ext4::SpaceUsage::default(), 0)
}

pub(super) fn pipefs<U: User>(output: usize) -> Result<usize> {
    write::<U>(output, 0x5049_5045, 4096, ext4::SpaceUsage::default(), 0)
}

pub(super) fn sockfs<U: User>(output: usize) -> Result<usize> {
    write::<U>(output, 0x534f_434b, 4096, ext4::SpaceUsage::default(), 0)
}

fn write<U: User>(
    output: usize,
    magic: u64,
    block_size: u64,
    usage: ext4::SpaceUsage,
    status: u64,
) -> Result<usize> {
    let mut bytes = [0; 120];
    // Seven 64-bit counts, two packed fsid words, name/fragment size,
    // flags and four reserved words.
    let words = [
        magic,
        block_size,
        usage.blocks,
        usage.free_blocks,
        usage.available_blocks,
        usage.inodes,
        usage.free_inodes,
        usage.fsid,
        255,
        block_size,
        0x20 | status, // ST_VALID
    ];
    for (field, word) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(words) {
        *field = word.to_le_bytes();
    }
    U::store(output, &bytes)?;
    Ok(0)
}

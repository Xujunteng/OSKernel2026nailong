// SPDX-License-Identifier: GPL-3.0-only
//! The Linux asm-generic LP64 statfs ABI shared by RISC-V and LoongArch.
use super::{Ext4, FileState, ReadAt, Result, User, errno, ext4, fat, procfs};

impl FileState {
    pub(super) fn statfs<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
        output: usize,
    ) -> Result<usize> {
        let (magic, block_size, usage) = if fat::contains(inode) {
            let (size, usage) = self.mount.borrow().statfs(fs.storage())?;
            (0x4d44_u64, size, usage)
        } else if procfs::is_proc(inode) {
            (0x9fa0, 4096, ext4::SpaceUsage::default())
        } else {
            (0xef53, 4096, fs.space_usage().map_err(errno)?)
        };
        write::<U>(output, magic, block_size, usage)
    }
}

fn write<U: User>(
    output: usize,
    magic: u64,
    block_size: u64,
    usage: ext4::SpaceUsage,
) -> Result<usize> {
    let mut bytes = [0; 120];
    // Seven 64-bit counts, two packed fsid words, name/fragment size,
    // flags and four reserved words. Device-backed mounts are read-only.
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
        0x20 | 1, // ST_VALID | ST_RDONLY
    ];
    for (field, word) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(words) {
        *field = word.to_le_bytes();
    }
    U::store(output, &bytes)?;
    Ok(0)
}

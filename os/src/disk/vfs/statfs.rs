// SPDX-License-Identifier: GPL-3.0-only
//! The Linux asm-generic LP64 statfs ABI shared by RISC-V and LoongArch.
use super::{Ext4, ReadAt, Result, User, errno, ext4, procfs};

pub(super) fn write<U: User, R: ReadAt>(
    fs: &Ext4<'_, R>,
    inode: u32,
    output: usize,
) -> Result<usize> {
    let (magic, usage) = if procfs::is_proc(inode) {
        (0x9fa0_u64, ext4::SpaceUsage::default())
    } else {
        (0xef53, fs.space_usage().map_err(errno)?)
    };
    let mut bytes = [0; 120];
    // Seven 64-bit counts, two packed fsid words, name/fragment size,
    // flags and four reserved words. Both exposed mounts are read-only.
    let words = [
        magic,
        4096,
        usage.blocks,
        usage.free_blocks,
        usage.available_blocks,
        usage.inodes,
        usage.free_inodes,
        usage.fsid,
        255,
        4096,
        0x20 | 1, // ST_VALID | ST_RDONLY
    ];
    for (field, word) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(words) {
        *field = word.to_le_bytes();
    }
    U::store(output, &bytes)?;
    Ok(0)
}

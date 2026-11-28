// SPDX-License-Identifier: GPL-3.0-only
//! Read-only proc entries for the disk runner's fixed mount namespace.
use super::{FIRST_INODE, Metadata, ext4};

// Real EXT4 inode numbers must be below ROOT. RAM files start at FIRST_INODE.
pub(super) const ROOT: u32 = FIRST_INODE - 2;
pub(super) const MOUNTS: u32 = FIRST_INODE - 1;
pub(super) const ENTRIES: &[(u32, u8, &[u8])] = &[
    (ROOT, 4, b"."),
    (ext4::ROOT, 4, b".."),
    (MOUNTS, 8, b"mounts"),
];

// mount/umount are not implemented. The EXT4 input is mounted read-only and
// temporary suite files live in a RAM overlay, never on the underlying medium.
const MOUNT_TABLE: &[u8] = b"/dev/root / ext4 ro 0 0\nproc /proc proc ro 0 0\n";

pub(super) fn is_proc(inode: u32) -> bool {
    matches!(inode, ROOT | MOUNTS)
}

pub(super) fn metadata(inode: u32) -> Option<Metadata> {
    let (mode, links, size) = match inode {
        ROOT => (0o40555, 2, 0),
        MOUNTS => (0o100444, 1, MOUNT_TABLE.len() as u64),
        _ => return None,
    };
    Some(Metadata {
        inode,
        mode,
        size,
        uid: 0,
        gid: 0,
        links,
        blocks: 0,
        atime: (0, 0),
        mtime: (0, 0),
        ctime: (0, 0),
    })
}

pub(super) fn read_mounts(offset: u64, output: &mut [u8]) -> usize {
    let rest = MOUNT_TABLE.get(offset as usize..).unwrap_or_default();
    let count = rest.len().min(output.len());
    output[..count].copy_from_slice(&rest[..count]);
    count
}

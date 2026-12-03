// SPDX-License-Identifier: GPL-3.0-only
//! The asm-generic 64-bit System V IPC metadata ABI used by both disk suites.
#[derive(Clone, Copy)]
pub(crate) struct Metadata {
    pub key: i32,
    pub mode: u32,
    pub nattch: usize,
    pub atime: u64,
    pub dtime: u64,
    pub last_pid: u32,
    uid: u32,
    gid: u32,
    ctime: u64,
}

impl Metadata {
    pub const fn new(key: i32, flags: usize, (uid, gid): (u32, u32), now: u64) -> Self {
        Self {
            key,
            mode: flags as u32 & 0o777,
            uid,
            gid,
            nattch: 0,
            atime: 0,
            dtime: 0,
            ctime: now,
            last_pid: 0,
        }
    }

    pub fn require(&self, permissions: u32) -> Result<(), isize> {
        // Suite processes share the creator's UID, without CAP_IPC_OWNER.
        if permissions & !((self.mode >> 6) & 7) == 0 {
            Ok(())
        } else {
            Err(-13)
        }
    }

    pub fn set(&mut self, bytes: &[u8; 112], now: u64) -> Result<(), isize> {
        let field = |offset| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        let (uid, gid) = (field(4), field(8));
        if uid == u32::MAX || gid == u32::MAX {
            return Err(-22);
        }
        self.uid = uid;
        self.gid = gid;
        self.mode = (self.mode & !0o777) | (field(20) & 0o777);
        self.ctime = now;
        Ok(())
    }

    pub fn status(&self, size: usize, creator: u32, (cuid, cgid): (u32, u32)) -> [u8; 112] {
        let mut out = [0; 112];
        out[..4].copy_from_slice(&self.key.to_le_bytes());
        for (offset, field) in [
            (4, self.uid),
            (8, self.gid),
            (12, cuid),
            (16, cgid),
            (20, self.mode),
            (80, creator),
            (84, self.last_pid),
        ] {
            out[offset..offset + 4].copy_from_slice(&field.to_le_bytes());
        }
        for (offset, field) in [
            (48, size as u64),
            (56, self.atime),
            (64, self.dtime),
            (72, self.ctime),
            (88, self.nattch as u64),
        ] {
            out[offset..offset + 8].copy_from_slice(&field.to_le_bytes());
        }
        out
    }
}

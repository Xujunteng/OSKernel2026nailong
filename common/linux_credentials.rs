// SPDX-License-Identifier: GPL-3.0-only
//! Per-thread Linux credentials, shared by the RV and LA disk suites.
//! A raw ID syscall changes only the caller. libc coordinates POSIX threads.
//! No user namespaces, file capabilities, or set-ID executable transitions.

const EPERM: isize = -1;
const EINVAL: isize = -22;
const UNCHANGED: u32 = u32::MAX;
// Inline storage bounds the cost of fork and avoids allocation in syscall paths.
const MAX_GROUPS: usize = 32;
pub(crate) const CAP_CHOWN: u64 = 1;
pub(crate) const CAP_DAC_OVERRIDE: u64 = 1 << 1;
pub(crate) const CAP_DAC_READ_SEARCH: u64 = 1 << 2;
pub(crate) const CAP_FOWNER: u64 = 1 << 3;
pub(crate) const CAP_FSETID: u64 = 1 << 4;
pub(crate) const CAP_KILL: u64 = 1 << 5;
const CAP_SETPCAP: u64 = 1 << 8;
const CAP_NET_RAW: u64 = 1 << 13;
const CAP_SETGID: u64 = 1 << 6;
const CAP_SETUID: u64 = 1 << 7;
pub(crate) const CAP_NET_BIND_SERVICE: u64 = 1 << 10;
pub(crate) const CAP_SYS_CHROOT: u64 = 1 << 18;
const CAP_SYS_PTRACE: u64 = 1 << 19;
pub(crate) const CAP_SYS_ADMIN: u64 = 1 << 21;
pub(crate) const CAP_SYS_NICE: u64 = 1 << 23;
pub(crate) const CAP_SYS_RESOURCE: u64 = 1 << 24;
pub(crate) const CAP_SYS_TIME: u64 = 1 << 25;
pub(crate) const CAP_MKNOD: u64 = 1 << 27;
pub(crate) const CAP_WAKE_ALARM: u64 = 1 << 35;
// Linux CAP_FS_MASK includes device creation, but not mount administration.
const FS_CAPS: u64 =
    CAP_CHOWN | CAP_DAC_OVERRIDE | CAP_DAC_READ_SEARCH | CAP_FOWNER | CAP_FSETID | CAP_MKNOD;
const SUPPORTED: u64 = FS_CAPS
    | CAP_KILL
    | CAP_SETPCAP
    | CAP_NET_RAW
    | CAP_SETGID
    | CAP_SETUID
    | CAP_NET_BIND_SERVICE
    | CAP_SYS_CHROOT
    | CAP_SYS_PTRACE
    | CAP_SYS_ADMIN
    | CAP_SYS_NICE
    | CAP_SYS_RESOURCE
    | CAP_SYS_TIME
    | CAP_WAKE_ALARM;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Ids {
    pub real: u32,
    pub effective: u32,
    pub saved: u32,
    pub fs: u32,
}

impl Ids {
    const ROOT: Self = Self {
        real: 0,
        effective: 0,
        saved: 0,
        fs: 0,
    };

    fn values(self) -> [u32; 3] {
        [self.real, self.effective, self.saved]
    }

    fn set(&mut self, id: u32, privileged: bool) -> Result<(), isize> {
        if id == UNCHANGED {
            return Err(EINVAL);
        }
        if privileged {
            self.real = id;
            self.saved = id;
        } else if id != self.real && id != self.saved {
            return Err(EPERM);
        }
        self.effective = id;
        self.fs = id;
        Ok(())
    }

    fn set_re(&mut self, r: u32, e: u32, privileged: bool) -> Result<(), isize> {
        if !privileged
            && (!(r == UNCHANGED || r == self.real || r == self.effective)
                || (e != UNCHANGED && !self.values().contains(&e)))
        {
            return Err(EPERM);
        }
        let old_real = self.real;
        if r != UNCHANGED {
            self.real = r;
        }
        if e != UNCHANGED {
            self.effective = e;
        }
        if r != UNCHANGED || (e != UNCHANGED && e != old_real) {
            self.saved = self.effective;
        }
        self.fs = self.effective;
        Ok(())
    }

    // 三个候选值一律对照调用前的身份集合。若逐项写回再检查下一项，
    // 前一步刚设置的值就会错误地改变后续判断所依据的集合。
    fn set_res(&mut self, ids: [u32; 3], privileged: bool) -> Result<(), isize> {
        let old = self.values();
        if !privileged && ids.iter().any(|i| *i != UNCHANGED && !old.contains(i)) {
            return Err(EPERM);
        }
        if ids
            .iter()
            .zip(old)
            .all(|(&new, prev)| new == UNCHANGED || new == prev)
            && (ids[1] == UNCHANGED || ids[1] == self.fs)
        {
            return Ok(());
        }
        for (dst, value) in [&mut self.real, &mut self.effective, &mut self.saved]
            .into_iter()
            .zip(ids)
        {
            if value != UNCHANGED {
                *dst = value;
            }
        }
        self.fs = self.effective;
        Ok(())
    }

    fn set_fs(&mut self, id: u32, privileged: bool) -> isize {
        let old = self.fs;
        if id != UNCHANGED && (privileged || self.values().contains(&id)) {
            self.fs = id;
        }
        old as isize
    }

    fn after_exec(&mut self) {
        self.saved = self.effective;
        self.fs = self.effective;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Credentials {
    pub uid: Ids,
    pub gid: Ids,
    groups: [u32; MAX_GROUPS],
    count: usize,
    pub effective: u64,
    pub permitted: u64,
    pub inheritable: u64,
    // Per-thread ceiling. Fork copies it, exec must never reset it.
    pub bounding: u64,
}

impl Default for Credentials {
    fn default() -> Self {
        Self::ROOT
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Access {
    Real,
    Effective,
    #[allow(dead_code)] // Used by directory search and open in the VFS integration.
    Filesystem,
}

impl Credentials {
    pub const ROOT: Self = Self {
        uid: Ids::ROOT,
        gid: Ids::ROOT,
        groups: [0; MAX_GROUPS],
        count: 0,
        effective: SUPPORTED,
        permitted: SUPPORTED,
        inheritable: 0,
        bounding: SUPPORTED,
    };

    pub fn groups(&self) -> &[u32] {
        &self.groups[..self.count]
    }

    /// Pass CAP_* masks, not Linux capability numbers.
    pub fn capable(&self, cap: u64) -> bool {
        self.effective & cap == cap
    }

    /// access(2) checks real IDs. AT_EACCESS uses the effective IDs.
    /// Ordinary filesystem operations use fsuid/fsgid and effective capabilities.
    pub fn allows(&self, which: Access, owner: u32, group: u32, mode: u16, mask: u32) -> bool {
        let (uid, gid, caps) = match which {
            Access::Real => (
                self.uid.real,
                self.gid.real,
                if self.uid.real == 0 {
                    self.permitted
                } else {
                    0
                },
            ),
            Access::Effective => (self.uid.effective, self.gid.effective, self.effective),
            Access::Filesystem => (self.uid.fs, self.gid.fs, self.effective),
        };
        let shift = if uid == owner {
            6
        } else if gid == group || self.groups().binary_search(&group).is_ok() {
            3
        } else {
            0
        };
        let directory = mode & 0o170000 == 0o040000;
        let execute = mask & 1 != 0;
        mask & !7 == 0
            && (u32::from(mode >> shift) & mask == mask
                || (caps & CAP_DAC_OVERRIDE != 0 && (directory || !execute || mode & 0o111 != 0))
                || (caps & CAP_DAC_READ_SEARCH != 0 && mask & 2 == 0 && (directory || !execute)))
    }

    /// PTRACE_MODE_READ_FSCREDS for a single user namespace. The caller of
    /// this predicate supplies the target address space's dumpable flag.
    pub fn can_read_maps(&self, target: &Self, same_group: bool, dumpable: bool) -> bool {
        same_group
            || self.capable(CAP_SYS_PTRACE)
            || (dumpable
                && target.uid.values() == [self.uid.fs; 3]
                && target.gid.values() == [self.gid.fs; 3]
                && target.permitted & !self.effective == 0)
    }

    pub fn auxv(&self) -> [usize; 4] {
        [
            self.uid.real,
            self.uid.effective,
            self.gid.real,
            self.gid.effective,
        ]
        .map(|id| id as usize)
    }

    pub fn invalidates_dumpability(&self, old: &Self) -> bool {
        self.uid.effective != old.uid.effective
            || self.gid.effective != old.gid.effective
            || self.uid.fs != old.uid.fs
            || self.gid.fs != old.gid.fs
            || self.permitted & !old.permitted != 0
    }

    pub fn normal_dumpability(&self) -> bool {
        self.uid.real == self.uid.effective && self.gid.real == self.gid.effective
    }

    pub fn after_exec(&mut self) {
        self.uid.after_exec();
        self.gid.after_exec();
        self.permitted = if self.uid.real == 0 || self.uid.effective == 0 {
            // Ordinary root exec, with no set-ID or file capability support.
            self.bounding | self.inheritable
        } else {
            0
        };
        self.effective = if self.uid.effective == 0 {
            self.permitted
        } else {
            0
        };
    }

    fn fix_caps(&mut self, old: Ids) {
        if old.values().contains(&0) && !self.uid.values().contains(&0) {
            self.permitted = 0;
            self.effective = 0;
        }
        if old.effective == 0 && self.uid.effective != 0 {
            self.effective = 0;
        } else if old.effective != 0 && self.uid.effective == 0 {
            self.effective = self.permitted;
        }
    }

    pub fn syscall(
        &mut self,
        id: usize,
        args: [usize; 6],
        tid: usize,
        load: impl Fn(usize, &mut [u8]) -> Result<(), isize>,
        store: impl Fn(usize, &[u8]) -> Result<(), isize>,
        lookup: impl FnOnce(usize) -> Option<Self>,
    ) -> Result<isize, isize> {
        let [a, b, c, ..] = args;
        let [r, e, s] = [a as u32, b as u32, c as u32];
        let (setuid, setgid) = (self.capable(CAP_SETUID), self.capable(CAP_SETGID));
        let old = self.uid;
        match id {
            90 | 91 => {
                const V1: u32 = 0x19980330;
                const V2: u32 = 0x20071026;
                const V3: u32 = 0x20080522;
                let mut word = [0; 4];
                load(a, &mut word)?;
                let size = match u32::from_ne_bytes(word) {
                    V1 => 12,
                    V2 | V3 => 24,
                    _ => {
                        store(a, &V3.to_ne_bytes())?;
                        return if id == 90 && b == 0 {
                            Ok(0)
                        } else {
                            Err(EINVAL)
                        };
                    }
                };
                if id == 90 && b == 0 {
                    return Ok(0);
                }
                load(a.checked_add(4).ok_or(-14isize)?, &mut word)?;
                let target = i32::from_ne_bytes(word);
                let mut bytes = [0; 24];
                if id == 90 {
                    if target < 0 {
                        return Err(EINVAL);
                    }
                    let other;
                    let cred = if target == 0 || target as usize == tid {
                        &*self
                    } else {
                        other = lookup(target as usize).ok_or(-3isize)?;
                        &other
                    };
                    // Two consecutive Linux capability records, each with
                    // effective, permitted and inheritable 32-bit words.
                    for (i, mask) in [cred.effective, cred.permitted, cred.inheritable]
                        .into_iter()
                        .enumerate()
                    {
                        let off = i * 4;
                        bytes[off..off + 4].copy_from_slice(&(mask as u32).to_ne_bytes());
                        bytes[12 + off..16 + off]
                            .copy_from_slice(&((mask >> 32) as u32).to_ne_bytes());
                    }
                    store(b, &bytes[..size])?;
                } else {
                    if target != 0 && target as usize != tid {
                        return Err(EPERM);
                    }
                    load(b, &mut bytes[..size])?;
                    // V1 only supplied the low record. The high record
                    // remains zero, so it cannot silently retain privileges.
                    let part = |n: usize| {
                        u64::from(u32::from_ne_bytes(bytes[n..n + 4].try_into().unwrap()))
                    };
                    let [eff, perm, inh] = [0, 4, 8].map(|n| part(n) | (part(n + 12) << 32));
                    if eff & !perm != 0
                        || perm & !self.permitted != 0
                        || inh & !(self.bounding | self.inheritable) != 0
                        || (!self.capable(CAP_SETPCAP)
                            && inh & !(self.permitted | self.inheritable) != 0)
                    {
                        return Err(EPERM);
                    }
                    (self.effective, self.permitted, self.inheritable) = (eff, perm, inh);
                }
            }
            143 => self.gid.set_re(r, e, setgid)?,
            144 => self.gid.set(r, setgid)?,
            145 => self.uid.set_re(r, e, setuid)?,
            146 => self.uid.set(r, setuid)?,
            147 => self.uid.set_res([r, e, s], setuid)?,
            149 => self.gid.set_res([r, e, s], setgid)?,
            148 | 150 => {
                let ids = if id == 148 { self.uid } else { self.gid };
                for (ptr, value) in [a, b, c].into_iter().zip(ids.values()) {
                    store(ptr, &value.to_ne_bytes())?;
                }
            }
            151 => {
                let previous = self.uid.set_fs(r, setuid);
                if previous == 0 && self.uid.fs != 0 {
                    self.effective &= !FS_CAPS;
                } else if previous != 0 && self.uid.fs == 0 {
                    self.effective |= self.permitted & FS_CAPS;
                }
                return Ok(previous);
            }
            152 => return Ok(self.gid.set_fs(r, setgid)),
            158 => {
                if (a as i32) < 0 || (r != 0 && (r as usize) < self.count) {
                    return Err(EINVAL);
                }
                if r != 0 {
                    for (n, group) in self.groups().iter().enumerate() {
                        store(b.checked_add(n * 4).ok_or(-14isize)?, &group.to_ne_bytes())?;
                    }
                }
                return Ok(self.count as isize);
            }
            159 => {
                if !setgid {
                    return Err(EPERM);
                }
                let n = r as usize;
                if n > MAX_GROUPS {
                    return Err(EINVAL);
                }
                let mut groups = [0; MAX_GROUPS];
                for (i, group) in groups[..n].iter_mut().enumerate() {
                    let mut word = [0; 4];
                    load(b.checked_add(i * 4).ok_or(-14isize)?, &mut word)?;
                    *group = u32::from_ne_bytes(word);
                    if *group == UNCHANGED {
                        return Err(EINVAL);
                    }
                }
                groups[..n].sort_unstable();
                self.groups = groups;
                self.count = n;
            }
            // PR_CAPBSET_READ / PR_CAPBSET_DROP. The Linux ABI numbers
            // through CAP_CHECKPOINT_RESTORE are defined; capabilities not
            // implemented by the kernel are absent from the bounding set.
            167 if matches!(r, 23 | 24) => {
                if e > 40 {
                    return Err(EINVAL);
                }
                let mask = 1u64 << e;
                if r == 23 {
                    return Ok(isize::from(self.bounding & mask != 0));
                }
                if !self.capable(CAP_SETPCAP) {
                    return Err(EPERM);
                }
                // Dropping a bound does not revoke existing active rights.
                self.bounding &= !mask;
            }
            174 => return Ok(self.uid.real as isize),
            175 => return Ok(self.uid.effective as isize),
            176 => return Ok(self.gid.real as isize),
            177 => return Ok(self.gid.effective as isize),
            _ => return Err(-38),
        }
        self.fix_caps(old);
        Ok(0)
    }
}

/// PR_GET_DUMPABLE and PR_SET_DUMPABLE affect all threads sharing the image.
pub(crate) fn dumpability(flag: &mut bool, args: [usize; 6]) -> isize {
    match (args[0] as i32, args[1]) {
        (3, _) => isize::from(*flag),
        (4, value @ 0..=1) => {
            *flag = value != 0;
            0
        }
        (4, _) => EINVAL,
        _ => -38,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEEP: usize = usize::MAX;

    fn change(
        c: &mut Credentials,
        id: usize,
        a: usize,
        b: usize,
        d: usize,
    ) -> Result<isize, isize> {
        c.syscall(
            id,
            [a, b, d, 0, 0, 0],
            7,
            |_, _| Err(-14),
            |_, _| Err(-14),
            |_| None,
        )
    }

    #[test]
    fn credentials_drop_restore_and_irreversible_setuid() {
        let mut c = Credentials::ROOT;
        assert_eq!(change(&mut c, 149, 4, 5, 6), Ok(0));
        assert_eq!(change(&mut c, 147, 20, 21, 0), Ok(0));
        assert!(!c.capable(CAP_SYS_CHROOT));
        let original = c;
        assert_eq!(change(&mut c, 147, 20, 0, 22), Err(EPERM));
        assert_eq!(change(&mut c, 143, 6, KEEP, 0), Err(EPERM));
        assert_eq!(c, original);
        assert_eq!(change(&mut c, 147, KEEP, 0, KEEP), Ok(0));
        assert!(c.capable(CAP_SYS_CHROOT));
        assert_eq!(change(&mut c, 146, 42, 0, 0), Ok(0));
        assert_eq!(c.uid.values(), [42; 3]);
        assert_eq!((c.effective, c.permitted), (0, 0));
        assert_eq!(change(&mut c, 146, 0, 0, 0), Err(EPERM));
        assert_eq!(change(&mut c, 146, KEEP, 0, 0), Err(EINVAL));
        assert_eq!(change(&mut c, 151, 0, 0, 0), Ok(42));
        assert_eq!(c.uid.fs, 42);
    }

    #[test]
    fn filesystem_identity_is_distinct_and_directory_search_uses_groups() {
        let mut c = Credentials::ROOT;
        assert!(!c.allows(Access::Filesystem, 0, 0, 0o100600, 1));
        assert!(c.allows(Access::Filesystem, 0, 0, 0o040000, 1));
        assert_eq!(change(&mut c, 151, 99, 0, 0), Ok(0));
        assert_eq!(change(&mut c, 152, 100, 0, 0), Ok(0));
        assert!(c.capable(CAP_SYS_CHROOT));
        assert!(!c.capable(CAP_DAC_OVERRIDE));
        assert!(c.allows(Access::Real, 0, 0, 0o040700, 1));
        assert!(c.allows(Access::Effective, 0, 0, 0o040700, 1));
        assert!(!c.allows(Access::Filesystem, 0, 0, 0o040700, 1));
        assert!(c.allows(Access::Filesystem, 99, 0, 0o040100, 1));
        assert!(c.allows(Access::Filesystem, 0, 100, 0o040010, 1));
        let groups = [12u32, 7];
        let result = c.syscall(
            159,
            [2, 0, 0, 0, 0, 0],
            7,
            |p, out| {
                out.copy_from_slice(&groups[p / 4].to_ne_bytes());
                Ok(())
            },
            |_, _| Err(-14),
            |_| None,
        );
        assert_eq!(result, Ok(0));
        assert_eq!(c.groups(), &[7, 12]);
        assert!(c.allows(Access::Filesystem, 0, 12, 0o040010, 1));
        assert!(!c.allows(Access::Filesystem, 99, 12, 0o040010, 1));
        assert_eq!(change(&mut c, 159, 2, 0, 0), Err(-14));
        assert_eq!(change(&mut c, 159, MAX_GROUPS + 1, 0, 0), Err(EINVAL));
        assert_eq!(change(&mut c, 158, 1, 0, 0), Err(EINVAL));
        assert_eq!(c.groups(), &[7, 12]);
        assert_eq!(change(&mut c, 151, 0, 0, 0), Ok(99));
        assert!(c.capable(CAP_DAC_OVERRIDE));
    }

    #[test]
    fn fsuid_drops_mknod_but_never_grants_unpermitted_caps() {
        let mut c = Credentials::ROOT;
        let original = c;
        assert!(c.capable(CAP_MKNOD | CAP_SYS_ADMIN));
        assert_eq!(change(&mut c, 151, 1001, 0, 0), Ok(0));
        assert!(!c.capable(CAP_MKNOD));
        assert!(c.capable(CAP_SYS_ADMIN));
        assert_eq!(c.permitted, original.permitted);
        assert_eq!(change(&mut c, 151, 0, 0, 0), Ok(1001));
        assert_eq!(c, original);

        c.permitted &= !CAP_MKNOD;
        c.effective &= !(CAP_MKNOD | CAP_SYS_ADMIN);
        assert_eq!(change(&mut c, 151, 1001, 0, 0), Ok(0));
        assert_eq!(change(&mut c, 151, 0, 0, 0), Ok(1001));
        assert_eq!(c.effective & (CAP_MKNOD | CAP_SYS_ADMIN), 0);
    }

    #[test]
    fn maps_checks_the_target_and_uses_the_callers_filesystem_ids() {
        let mut c = Credentials::ROOT;
        change(&mut c, 144, 12, 0, 0).unwrap();
        change(&mut c, 146, 34, 0, 0).unwrap();
        let mut target = c;
        assert!(c.can_read_maps(&target, false, true));
        assert!(!c.can_read_maps(&target, false, false));
        assert!(c.can_read_maps(&target, true, false));
        target.uid.saved = 0;
        assert!(!c.can_read_maps(&target, false, true));
        assert!(Credentials::ROOT.can_read_maps(&target, false, false));
        target = c;
        target.permitted = CAP_SYS_CHROOT;
        assert!(!c.can_read_maps(&target, false, true));
        c.uid.fs = 35;
        target.permitted = 0;
        assert!(!c.can_read_maps(&target, false, true));
    }

    #[test]
    fn wake_alarm_bound_uses_the_high_word_and_survives_exec() {
        let mut c = Credentials::ROOT;
        assert_eq!(change(&mut c, 167, 23, 35, 0), Ok(1));
        assert_eq!(change(&mut c, 167, 24, 35, 0), Ok(0));
        assert_eq!(change(&mut c, 167, 23, 35, 0), Ok(0));
        assert_eq!(change(&mut c, 167, 23, 3, 0), Ok(1));
        c.after_exec();
        assert_eq!(change(&mut c, 167, 23, 35, 0), Ok(0));
        assert!(c.capable(CAP_FOWNER));
    }

    #[test]
    fn capability_ceiling_is_private_monotonic_and_survives_exec() {
        let mut c = Credentials::ROOT;
        let mut sibling = c;
        assert_eq!(change(&mut c, 167, 23, 5, 0), Ok(1));
        assert_eq!(change(&mut c, 167, 24, 5, 0), Ok(0));
        assert!(c.capable(CAP_KILL));
        assert_eq!(change(&mut c, 167, 23, 5, 0), Ok(0));
        assert_eq!(change(&mut sibling, 167, 23, 5, 0), Ok(1));
        assert_eq!(change(&mut c, 167, 23, 40, 0), Ok(0));
        assert_eq!(change(&mut c, 167, 23, 41, 0), Err(EINVAL));
        c.after_exec();
        assert!(!c.capable(CAP_KILL));
        c.effective &= !CAP_SETPCAP;
        assert_eq!(change(&mut c, 167, 24, 13, 0), Err(EPERM));
        assert_eq!(change(&mut c, 167, 23, 13, 0), Ok(1));
    }

    #[test]
    fn capability_query_targets_and_dropping_permitted_is_final_until_exec() {
        let mut c = Credentials::ROOT;
        let mut target = c;
        change(&mut target, 146, 101, 0, 0).unwrap();
        let version = 0x20080522u32;
        let mut pid = 9u32;
        let mut data = [0u32; 6];
        let header = |p, out: &mut [u8]| {
            out.copy_from_slice(&(if p == 0 { version } else { pid }).to_ne_bytes());
            Ok(())
        };
        assert_eq!(
            c.syscall(
                90,
                [0, 8, 0, 0, 0, 0],
                7,
                header,
                |_, out| {
                    assert_eq!(out, &[0; 24]);
                    Ok(())
                },
                |id| if id == 9 { Some(target) } else { None }
            ),
            Ok(0)
        );
        pid = 0;
        let apply = |c: &mut Credentials, words: [u32; 6]| {
            c.syscall(
                91,
                [0, 8, 0, 0, 0, 0],
                7,
                |p, out| {
                    match p {
                        0 => out.copy_from_slice(&version.to_ne_bytes()),
                        4 => out.copy_from_slice(&pid.to_ne_bytes()),
                        _ => {
                            for (dst, value) in out.as_chunks_mut::<4>().0.iter_mut().zip(words) {
                                *dst = value.to_ne_bytes();
                            }
                        }
                    }
                    Ok(())
                },
                |_, _| Err(-14),
                |_| None,
            )
        };
        let mut restricted = c;
        restricted.permitted = CAP_SETPCAP;
        restricted.effective = CAP_SETPCAP;
        assert_eq!(
            apply(
                &mut restricted,
                [
                    CAP_SETPCAP as u32,
                    CAP_SETPCAP as u32,
                    CAP_NET_RAW as u32,
                    0,
                    0,
                    0
                ]
            ),
            Ok(0)
        );
        assert_eq!(change(&mut restricted, 167, 24, 5, 0), Ok(0));
        let before = restricted;
        assert_eq!(
            apply(&mut restricted, [0, 0, CAP_KILL as u32, 0, 0, 0]),
            Err(EPERM)
        );
        assert_eq!(restricted, before);
        assert_eq!(apply(&mut restricted, [0, 0, 0, 0, 0, 0]), Ok(0));
        assert_eq!(
            apply(&mut restricted, [0, 0, CAP_NET_RAW as u32, 0, 0, 0]),
            Err(EPERM)
        );

        data[1] = CAP_SYS_CHROOT as u32;
        assert_eq!(apply(&mut c, data), Ok(0));
        assert!(!c.capable(CAP_SYS_CHROOT));
        data[0] = CAP_SYS_CHROOT as u32;
        assert_eq!(apply(&mut c, data), Ok(0));
        assert!(c.capable(CAP_SYS_CHROOT));
        data[1] |= CAP_SETUID as u32;
        assert_eq!(apply(&mut c, data), Err(EPERM));
        assert_eq!(c.permitted, CAP_SYS_CHROOT);
    }
}

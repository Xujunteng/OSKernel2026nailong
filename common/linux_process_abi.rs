// SPDX-License-Identifier: GPL-3.0-only
//! Linux user ABI shared by the RISC-V and LoongArch disk-suite processes.

pub const UTS_VERSION: &[u8] = b"Nailong 0.1.0";

/// Single source of truth for each architecture's Linux compatibility release
/// and `/boot/config-<release>` filename.
pub const fn release(machine: &[u8]) -> (&'static [u8], &'static [u8]) {
    macro_rules! version {
        ($release:literal) => {
            ($release.as_bytes(), concat!("config-", $release).as_bytes())
        };
    }
    match machine {
        b"riscv64" => version!("4.15.0-nailong"),
        b"loongarch64" => version!("5.19.0-nailong"),
        _ => version!("0.1.0"),
    }
}

pub const CURRENT_MACHINE: &[u8] = if cfg!(target_arch = "loongarch64") {
    b"loongarch64"
} else {
    b"riscv64"
};

pub const CURRENT_RELEASE: &[u8] = release(CURRENT_MACHINE).0;
pub const CURRENT_BOOT_CONFIG: &[u8] = release(CURRENT_MACHINE).1;

const UTS_FIELD_LEN: usize = 65;

/// Encode Linux new_utsname as six separately NUL-terminated byte arrays.
pub fn utsname(machine: &[u8]) -> [u8; 6 * UTS_FIELD_LEN] {
    let mut result = [0; 6 * UTS_FIELD_LEN];
    // Report each port's Linux userspace baseline. Keep the project's
    // version in the version field, separate from the compatibility release.
    let (release, _) = release(machine);
    let version: &[u8] = match machine {
        b"riscv64" | b"loongarch64" => UTS_VERSION,
        _ => b"Nailong",
    };
    let fields: [&[u8]; 6] = [b"Linux", b"nailong", release, version, machine, b"(none)"];
    for (out, value) in result
        .as_chunks_mut::<UTS_FIELD_LEN>()
        .0
        .iter_mut()
        .zip(fields)
    {
        let len = value.len().min(UTS_FIELD_LEN - 1);
        out[..len].copy_from_slice(&value[..len]);
    }
    result
}

/// Both syscall arguments have 32-bit Linux types even on these 64-bit targets.
pub fn validate_wait4(raw_pid: usize, raw_options: usize) -> Result<(), isize> {
    const WNOHANG: u32 = 1;
    const WUNTRACED: u32 = 2;
    const WCONTINUED: u32 = 8;
    const WNOTHREAD: u32 = 1 << 29;
    const WALL: u32 = 1 << 30;
    const WCLONE: u32 = 1 << 31;
    let supported = WNOHANG | WUNTRACED | WCONTINUED | WNOTHREAD | WALL | WCLONE;
    if raw_options as u32 & !supported != 0 {
        return Err(-22); // EINVAL
    }
    if raw_pid as i32 == i32::MIN {
        return Err(-3); // ESRCH: the requested process group ID cannot be represented
    }
    Ok(())
}

/// With no child status to report, wait4 never writes to status or rusage.
#[cfg(any(test, target_arch = "riscv64"))]
pub fn wait4_without_children(raw_pid: usize, raw_options: usize) -> isize {
    validate_wait4(raw_pid, raw_options).err().unwrap_or(-10) // ECHILD
}

/// Decode Linux clone_args before allocating a PID or taking a reference.
/// Only forward flags implemented by both backends. Other requests can
/// still fall back to clone without silently dropping unsupported fields.
pub fn decode_clone3(
    [addr, len, ..]: [usize; 6],
    mut load: impl FnMut(usize, &mut [u8]) -> Result<(), isize>,
    writable: impl FnOnce(usize, usize) -> bool,
) -> Result<([usize; 6], Option<usize>), isize> {
    const INTO: usize = 1 << 33;
    const CLEAR_SIGHAND: usize = 1 << 32;
    const VM: usize = 0x100;
    const FS: usize = 0x200;
    const SIGHAND: usize = 0x800;
    const PIDFD: usize = 0x1000;
    const PARENT: usize = 0x8000;
    const THREAD: usize = 0x10000;
    const NEWNS: usize = 0x20000;
    const SYSVSEM: usize = 0x40000;
    const DETACHED: usize = 0x400000;
    const FILES: usize = 0x400;
    const SETTLS: usize = 0x80000;
    const PARENT_SETTID: usize = 0x100000;
    const CHILD_CLEARTID: usize = 0x200000;
    const CHILD_SETTID: usize = 0x1000000;
    const NEWCGROUP: usize = 0x2000000;
    const NEWNET: usize = 0x40000000;
    if len < 64 {
        return Err(-22);
    }
    if len > 4096 {
        return Err(-7);
    }
    addr.checked_add(len).ok_or(-14isize)?;
    let mut buf = [0; 88];
    let mut end = len.min(buf.len());
    load(addr, &mut buf[..end])?;
    while end < len {
        let mut tail = [0; 64];
        let n = (len - end).min(tail.len());
        load(addr + end, &mut tail[..n])?;
        if tail[..n].iter().any(|&b| b != 0) {
            return Err(-7);
        }
        end += n;
    }
    let [
        flags,
        pidfd,
        child,
        parent,
        sig,
        stack,
        size,
        tls,
        tids,
        count,
        fd,
    ] = (*buf.as_chunks::<8>().0.first_chunk::<11>().unwrap()).map(usize::from_le_bytes);
    if flags >> 34 != 0
        || flags & (0x7f | DETACHED) != 0
        || sig > 64
        || (flags & (THREAD | PARENT) != 0 && sig != 0)
        || (flags & SIGHAND != 0 && (flags & VM == 0 || flags & CLEAR_SIGHAND != 0))
        || (flags & THREAD != 0 && flags & SIGHAND == 0)
        || (flags & FS != 0 && flags & NEWNS != 0)
        || (stack == 0) != (size == 0)
        || count > 32
        || (tids == 0) != (count == 0)
    {
        return Err(-22);
    }
    let top = stack.checked_add(size).ok_or(-22isize)?;
    let into = flags & INTO != 0;
    if into && (len < 88 || fd > i32::MAX as usize) {
        return Err(-22);
    }
    if flags & PIDFD != 0 && !writable(pidfd, 4) {
        return Err(-14);
    }
    // The common pthread subset shares the legacy clone ownership path.
    // clone3 supplies a stack base and size, and always uses a zero exit
    // signal for threads. Never translate pidfds, set_tid or cgroup moves.
    let sharing = VM | SIGHAND | THREAD;
    let optional = FS | FILES | SYSVSEM | SETTLS | PARENT_SETTID | CHILD_SETTID | CHILD_CLEARTID;
    if flags & sharing == sharing && flags & !(sharing | optional) == 0 && count == 0 {
        if stack == 0 || !top.is_multiple_of(16) {
            return Err(-22);
        }
        return Ok(([flags, top, parent, tls, child, 0], None));
    }
    let available = INTO
        | FILES
        | SETTLS
        | PARENT_SETTID
        | CHILD_SETTID
        | CHILD_CLEARTID
        | NEWNS
        | NEWCGROUP
        | NEWNET;
    if flags & !available != 0 || sig != 17 || count != 0 {
        // A legacy clone cannot express a destination cgroup.
        return Err(if into { -95 } else { -38 });
    }
    Ok((
        [(flags & !INTO) | sig, top, parent, tls, child, 0],
        into.then_some(fd),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone3_decodes_versions_and_preserves_cgroup_and_tid_fields() {
        fn decode(
            fields: [usize; 11],
            len: usize,
            extra: u8,
        ) -> Result<([usize; 6], Option<usize>), isize> {
            let mut buf = [extra; 160];
            buf[..88].copy_from_slice(fields.map(usize::to_le_bytes).as_flattened());
            decode_clone3(
                [0, len, 0, 0, 0, 0],
                |addr, out| {
                    out.copy_from_slice(buf.get(addr..addr + out.len()).ok_or(-14isize)?);
                    Ok(())
                },
                |addr, _| addr == 64,
            )
        }
        let into = 1usize << 33;
        let mut fields = [0, 0, 2, 3, 17, 16, 32, 4, 0, 0, 9];
        assert_eq!(decode(fields, 64, 0), Ok(([17, 48, 3, 4, 2, 0], None)));
        assert_eq!(decode(fields, 63, 0), Err(-22));
        fields[0] = into;
        assert_eq!(decode(fields, 80, 0), Err(-22));
        assert_eq!(decode(fields, 88, 0), Ok(([17, 48, 3, 4, 2, 0], Some(9))));
        assert_eq!(decode(fields, 160, 0), decode(fields, 88, 0));
        assert_eq!(decode(fields, 160, 1), Err(-7));
        assert_eq!(decode(fields, 161, 0), Err(-14));
        fields[10] = usize::MAX;
        assert_eq!(decode(fields, 88, 0), Err(-22));
        fields[10] = 0;
        for flags in [1 << 34, 0x800, 0x10000, 0x20200, 0x400000, 1] {
            fields[0] = flags;
            assert_eq!(decode(fields, 88, 0), Err(-22));
        }
        fields[0] = 0x1000;
        assert_eq!(decode(fields, 88, 0), Err(-14));
        fields[1] = 64;
        assert_eq!(decode(fields, 88, 0), Err(-38));
        fields[0] |= into;
        assert_eq!(decode(fields, 88, 0), Err(-95));
        fields[0] = 0;
        fields[6] = usize::MAX;
        assert_eq!(decode(fields, 88, 0), Err(-22));

        let thread = [0x3d0f00, 0, 2, 3, 0, 16, 64, 4, 0, 0, 0];
        for size in [64, 80, 88] {
            assert_eq!(
                decode(thread, size, 0),
                Ok(([0x3d0f00, 80, 3, 4, 2, 0], None))
            );
        }
        for (index, value, error) in [
            (0, 0x3d0f00 | into, -95),
            (0, 0x3d0f00 | (1 << 32), -22),
            (0, 0x3d0f00 | 0x4000, -38),
            (4, 17, -22),
            (5, 0, -22),
            (6, 63, -22),
            (6, usize::MAX, -22),
        ] {
            let mut bad = thread;
            bad[index] = value;
            assert_eq!(decode(bad, 88, 0), Err(error));
        }
        let mut explicit = thread;
        explicit[8..10].copy_from_slice(&[16, 1]);
        assert_eq!(decode(explicit, 88, 0), Err(-38));
    }

    #[test]
    fn uname_encodes_each_abi_field_including_padding() {
        let profiles: [(&[u8], &[u8], &[u8]); 2] = [
            (b"riscv64", b"4.15.0-nailong", b"Nailong 0.1.0"),
            (b"loongarch64", b"5.19.0-nailong", b"Nailong 0.1.0"),
        ];
        for (machine, release, version) in profiles {
            let data = utsname(machine);
            let expected: [&[u8]; 6] = [b"Linux", b"nailong", release, version, machine, b"(none)"];
            assert_eq!(data.len(), 390);
            for (field, value) in data.as_chunks::<65>().0.iter().zip(expected) {
                assert_eq!(&field[..value.len()], value);
                assert!(field[value.len()..].iter().all(|&c| c == 0));
            }
        }
    }

    #[test]
    fn wait4_checks_options_and_process_group_before_empty_child_set() {
        for pid in [usize::MAX, 0, 1, (-42_isize) as usize] {
            assert_eq!(wait4_without_children(pid, 0), -10);
            assert_eq!(wait4_without_children(pid, 1), -10);
            assert_eq!(wait4_without_children(pid, 0xe000_000b), -10);
        }
        assert_eq!(wait4_without_children(i32::MIN as usize, 0), -3);
        assert_eq!(wait4_without_children(i32::MIN as usize, 4), -22);
    }
}

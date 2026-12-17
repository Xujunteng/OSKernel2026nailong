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

#[cfg(test)]
mod tests {
    use super::*;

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

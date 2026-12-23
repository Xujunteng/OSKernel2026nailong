// SPDX-License-Identifier: GPL-3.0-only
//! Layout of the single-hart scratch Sv39 root. Keep the user trampoline
//! and saved contexts in slot 511, and never borrow a user subtree for S.

// Slot zero is reserved. Keep a small, fixed supervisor-only working
// set (1 MiB) out of the user frame recycler. All later slots are dynamic.
pub(crate) const WARM_STACKS: usize = 16;
const GIB: usize = 1 << 30;
pub(crate) const STACK_TOP: usize = usize::MAX - GIB + 1;
pub(crate) const DEVICE_BASE: usize = STACK_TOP - 2 * GIB;
const RAM: usize = 2;
const KERNEL: [usize; 3] = [
    RAM,
    (DEVICE_BASE >> 30) & 511,
    ((STACK_TOP - 1) >> 30) & 511,
];

pub(crate) fn stack(slot: usize, size: usize, guard: usize) -> Option<(usize, usize)> {
    let stride = size.checked_add(guard)?;
    let top = STACK_TOP.checked_sub(slot.checked_mul(stride)?)?;
    let bottom = top.checked_sub(size)?;
    (bottom >= STACK_TOP - GIB).then_some((bottom, top))
}

pub(crate) fn compose(
    out: &mut [usize; 512],
    user: &[usize; 512],
    kernel: &[usize; 512],
    end: usize,
    stack_bottom: usize,
) -> bool {
    // No huge leaves or conflicts, even invalid software-owned entries.
    // Use the old two-root trampoline if the board or ELF does not fit.
    // 用户根表中非零但无效的项也可能保存软件状态。先确认三个内核槽位都能借用，
    // 再写入临时根表，避免回退到双页表路径时留下部分覆盖的映射。
    if end > (RAM + 1) * GIB
        || !(STACK_TOP - GIB..STACK_TOP).contains(&stack_bottom)
        || KERNEL
            .iter()
            .any(|&i| user[i] != 0 || kernel[i] & 0x1f != 1)
    {
        return false;
    }
    out.copy_from_slice(user);
    for i in KERNEL {
        out[i] = kernel[i];
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_slots_stop_before_device_window_even_on_large_machines() {
        let last = (GIB - 65536) / (65536 + 4096);
        let a = stack(last, 65536, 4096).unwrap();
        assert_eq!(a.1 + 4096, stack(last - 1, 65536, 4096).unwrap().0);
        assert!(a.0 >= DEVICE_BASE + GIB);
        assert_eq!(stack(last + 1, 65536, 4096), None);
        assert_eq!(stack(usize::MAX, 65536, 4096), None);
    }

    #[test]
    fn preserves_user_subtrees_and_does_not_alias_low_devices_or_contexts() {
        let mut k = [0x401; 512];
        let mut u = [0; 512];
        let mut out = [usize::MAX; 512];
        u[0] = 0x801;
        u[511] = 0xc01;
        k[511] = 0x1001;
        assert_eq!(KERNEL, [2, 509, 510]);
        assert!(compose(&mut out, &u, &k, 3 * GIB, STACK_TOP - 65536));
        assert_eq!(out[0], u[0]);
        assert_eq!(out[511], u[511]);
        assert_eq!(out[1], 0);
        for i in KERNEL {
            assert_eq!(out[i], 0x401);
            assert_eq!(u[i], 0);
        }
    }

    #[test]
    fn collisions_or_invalid_supervisor_subtrees_leave_scratch_untouched() {
        let mut out = [0; 512];
        let mut valid =
            |u: &[usize; 512], k: &[usize; 512], end, stack| compose(&mut out, u, k, end, stack);
        let (mut u, mut k) = ([0; 512], [0x401; 512]);
        for i in KERNEL {
            for conflict in [0x100, 0x801, 0x817] {
                u[i] = conflict;
                assert!(!valid(&u, &k, 3 * GIB, STACK_TOP - GIB));
            }
            u[i] = 0;
            for invalid in [0, 0x403, 0x411] {
                k[i] = invalid;
                assert!(!valid(&u, &k, 3 * GIB, STACK_TOP - GIB));
            }
            k[i] = 0x401;
        }
        assert!(!valid(&u, &k, 3 * GIB + 1, STACK_TOP - 65536));
        assert!(!valid(&u, &k, 3 * GIB, STACK_TOP - GIB - 1));
        assert_eq!(out, [0; 512]);
    }
}

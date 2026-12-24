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

/// 单核内核为临时根页表预留 128 KiB。所有进程共享这个固定上限，
/// 不分配或复制下级页表。容量不足时轮换覆盖，始终避开正在使用的根。
pub(crate) const SHADOW_ROOTS: usize = 32;

pub(crate) struct RootOwners {
    users: [usize; SHADOW_ROOTS],
    next: usize,
}

impl RootOwners {
    pub(crate) const EMPTY: Self = Self {
        users: [0; SHADOW_ROOTS],
        next: 0,
    };

    /// 只有内核根未变、当前硬件根属于本池且期间无映射改动时，
    /// 用户 satp 才能用作标识。重建失败不发布新标签，也不能保留被覆写的旧标签。
    pub(crate) fn select(
        &mut self,
        current: usize,
        clean: bool,
        user: usize,
        compose: impl FnOnce(usize) -> bool,
    ) -> Option<usize> {
        if !clean || current >= SHADOW_ROOTS {
            self.users.fill(0);
        } else if user != 0 {
            if self.users[current] == user {
                return Some(current);
            }
            if let Some(index) = self.users.iter().position(|&tag| tag == user) {
                return Some(index);
            }
        }

        let mut slot = self.next;
        if slot == current {
            slot = (slot + 1) % SHADOW_ROOTS;
        }
        self.next = (slot + 1) % SHADOW_ROOTS;
        self.users[slot] = 0;
        if !compose(slot) {
            return None;
        }
        self.users[slot] = user;
        Some(slot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_rotate_without_rewriting_the_active_slot() {
        let mut cache = RootOwners::EMPTY;
        let mut active = usize::MAX;
        for user in 1..=SHADOW_ROOTS {
            active = cache
                .select(active, true, user, |dst| {
                    assert_ne!(dst, active);
                    true
                })
                .unwrap();
        }
        for user in 1..=SHADOW_ROOTS {
            active = cache
                .select(active, true, user, |_| panic!("cache miss"))
                .unwrap();
            assert_eq!(active, user - 1);
        }
        // 即将轮换的第一个槽刚好变为活动根，必须跳过它。
        let first = cache.select(active, true, 1, |_| false).unwrap();
        let slot = cache.select(first, true, 100, |dst| dst != first).unwrap();
        assert_eq!(slot, 1);
        assert_eq!(cache.select(slot, true, 1, |_| false), Some(first));
        assert_eq!(cache.select(first, true, 2, |_| false), None);
        assert_eq!(cache.select(first, true, 3, |_| false), None);
    }

    #[test]
    fn stale_or_failed_roots_cannot_be_reused() {
        let mut cache = RootOwners::EMPTY;
        let first = cache.select(usize::MAX, false, 1, |_| true).unwrap();
        let second = cache.select(first, true, 2, |_| true).unwrap();
        assert_eq!(cache.select(second, true, 2, |_| false), Some(second));
        assert_eq!(cache.select(second, false, 2, |_| false), None);
        assert_eq!(cache.select(second, true, 1, |_| false), None);
        let active = cache
            .select(second, true, 1, |slot| slot != second)
            .unwrap();
        assert_eq!(cache.select(usize::MAX, true, 1, |_| false), None);
        assert_eq!(cache.select(active, true, 0, |_| false), None);
        for _ in 0..SHADOW_ROOTS * 2 {
            let slot = cache.select(active, false, 4, |_| true).unwrap();
            assert_ne!(slot, active);
        }
    }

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

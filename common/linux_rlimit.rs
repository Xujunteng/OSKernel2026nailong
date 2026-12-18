// SPDX-License-Identifier: GPL-3.0-only
//! Linux 64-bit resource-limit ABI for the resources managed by the disk kernels.
#[derive(Clone, Copy)]
pub(crate) struct Limit {
    pub soft: usize,
    hard: usize,
}

impl Limit {
    pub(crate) const fn fixed(value: usize) -> Self {
        Self {
            soft: value,
            hard: value,
        }
    }

    fn update(&mut self, change: Option<Self>, allow_raise: bool) -> Result<Self, isize> {
        let prior = *self;
        if let Some(next) = change {
            if next.soft > next.hard {
                return Err(-22);
            }
            if next.hard > self.hard && !allow_raise {
                return Err(-1);
            }
            *self = next;
        }
        Ok(prior)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub fsize: Limit,
    pub stack: Limit,
    pub core: Limit,
    pub nproc: Limit,
    pub nofile: Limit,
    pub sigpending: Limit,
    pub nice: Limit,
}

impl Limits {
    pub(crate) const fn new(stack: usize, nofile: usize, sigpending: usize, tasks: usize) -> Self {
        Self {
            fsize: Limit::fixed(usize::MAX),
            stack: Limit::fixed(stack),
            core: Limit {
                soft: 0,
                hard: usize::MAX, // RLIM_INFINITY in the Linux LP64 ABI.
            },
            nproc: Limit::fixed(tasks),
            nofile: Limit::fixed(nofile),
            sigpending: Limit::fixed(sigpending),
            nice: Limit::fixed(0),
        }
    }

    pub(crate) fn apply(
        &mut self,
        resource: u32,
        change: Option<Limit>,
        privileged: bool,
    ) -> Result<Limit, isize> {
        let current = match resource {
            1 => &mut self.fsize,
            3 => &mut self.stack,
            4 => &mut self.core,
            6 => &mut self.nproc,
            7 => &mut self.nofile,
            11 => &mut self.sigpending,
            13 => &mut self.nice,
            // No per-process cap on CPU, data, RSS, locked memory, AS,
            // locks or RT runtime. Physical/VM capacity is independent.
            0 | 2 | 5 | 8..=10 | 15 => return query_only(usize::MAX, change),
            // No POSIX MQ quota or unprivileged RT priority boost.
            12 | 14 => return query_only(0, change),
            _ => return Err(-22),
        };
        // STACK, NPROC and NICE are policy limits.
        // Each loader still bounds the actual stack by its address layout.
        current.update(change, matches!(resource, 3 | 6 | 13) && privileged)
    }
}

// Report the effective policy without accepting an unenforced change.
fn query_only(value: usize, change: Option<Limit>) -> Result<Limit, isize> {
    if let Some(next) = change {
        if next.soft > next.hard {
            return Err(-22);
        }
        if next.soft != value || next.hard != value {
            return Err(-38);
        }
    }
    Ok(Limit::fixed(value))
}

/// A prlimit caller outside the target thread group needs matching
/// real/effective/saved IDs or the resource-management capability.
pub(crate) fn authorize(
    caller: &crate::linux_credentials::Credentials,
    target: &crate::linux_credentials::Credentials,
    same_group: bool,
) -> Result<bool, isize> {
    let privileged = caller.capable(crate::linux_credentials::CAP_SYS_RESOURCE);
    let matches = |id: u32, ids: crate::linux_credentials::Ids| {
        [ids.real, ids.effective, ids.saved] == [id; 3]
    };
    if !same_group
        && !privileged
        && !(matches(caller.uid.real, target.uid) && matches(caller.gid.real, target.gid))
    {
        return Err(-1);
    }
    Ok(privileged)
}

pub(crate) fn counted_uid(caller: &crate::linux_credentials::Credentials) -> Option<u32> {
    use crate::linux_credentials::{CAP_SYS_ADMIN, CAP_SYS_RESOURCE};
    (caller.uid.real != 0 && !caller.capable(CAP_SYS_ADMIN) && !caller.capable(CAP_SYS_RESOURCE))
        .then_some(caller.uid.real)
}

pub(crate) fn syscall(
    id: usize,
    [a, b, c, d, ..]: [usize; 6],
    load: impl FnOnce(usize, &mut [u8]) -> Result<(), isize>,
    store: impl FnOnce(usize, &[u8]) -> Result<(), isize>,
    update: impl FnOnce(i32, u32, Option<Limit>) -> Result<Limit, isize>,
) -> Result<(), isize> {
    let (pid, resource, new, old) = match id {
        163 => (0, a, 0, b),
        164 if b != 0 => (0, a, b, 0),
        164 => return Err(-14),
        261 => (a as i32, b, c, d),
        _ => unreachable!(),
    };
    // The two pointers may alias. Linux commits a valid change even when
    // copying the previous value back to userspace subsequently fails.
    let mut bytes = [0; 16];
    let change = if new == 0 {
        None
    } else {
        load(new, &mut bytes)?;
        Some(Limit {
            soft: usize::from_ne_bytes(bytes[..8].try_into().unwrap()),
            hard: usize::from_ne_bytes(bytes[8..].try_into().unwrap()),
        })
    };
    let prior = update(pid, resource as u32, change)?;
    if old != 0 || id == 163 {
        bytes[..8].copy_from_slice(&prior.soft.to_ne_bytes());
        bytes[8..].copy_from_slice(&prior.hard.to_ne_bytes());
        store(old, &bytes)?;
    }
    Ok(())
}
